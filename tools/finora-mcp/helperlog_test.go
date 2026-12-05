package main

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func useHelperLog(t *testing.T) {
	t.Cleanup(func() { helperLogFile = "" })
}

func TestFailureIsWrittenToHelperLogNextToThePlan(t *testing.T) {
	useHelperLog(t)
	dir := t.TempDir()
	plan := filepath.Join(dir, "apply.json")
	err := applyAndLog(plan, func(string) error { return errors.New("plan: bad checksum") })
	if err == nil {
		t.Fatal("the error was lost")
	}
	raw, rerr := os.ReadFile(filepath.Join(dir, "helper.log"))
	if rerr != nil || !strings.Contains(string(raw), "plan: bad checksum") {
		t.Fatalf("log %q, %v", raw, rerr)
	}
}

func TestPanicIsRecoveredAndLogged(t *testing.T) {
	useHelperLog(t)
	dir := t.TempDir()
	err := applyAndLog(filepath.Join(dir, "apply.json"), func(string) error { panic("boom") })
	if err == nil || !strings.Contains(err.Error(), "boom") {
		t.Fatalf("error %v", err)
	}
	raw, _ := os.ReadFile(filepath.Join(dir, "helper.log"))
	if !strings.Contains(string(raw), "panic: boom") {
		t.Fatalf("log %q", raw)
	}
}

func TestSuccessLeavesNoLog(t *testing.T) {
	useHelperLog(t)
	dir := t.TempDir()
	if err := applyAndLog(filepath.Join(dir, "apply.json"), func(string) error { return nil }); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(dir, "helper.log")); err == nil {
		t.Fatal("a log was written without a failure")
	}
}

func TestHelperLogFallsBackToTheTempFolderAndStaysSmall(t *testing.T) {
	if got := helperLogPath(filepath.Join(t.TempDir(), "missing", "apply.json")); filepath.Dir(got) != filepath.Clean(os.TempDir()) {
		t.Fatalf("unknown folder: %s", got)
	}
	if got := helperLogPath("apply.json"); filepath.Dir(got) != filepath.Clean(os.TempDir()) {
		t.Fatalf("relative path: %s", got)
	}

	useHelperLog(t)
	helperLogFile = filepath.Join(t.TempDir(), "helper.log")
	line := strings.Repeat("x", 3000)
	for i := 0; i < 100; i++ {
		appendHelperLog(line)
	}
	st, err := os.Stat(helperLogFile)
	if err != nil || st.Size() > maxHelperLog+maxLogEntry+64 {
		t.Fatalf("size %v, %v", st, err)
	}
	appendHelperLog(strings.Repeat("y", 100000))
	if st, _ := os.Stat(helperLogFile); st.Size() > maxHelperLog+maxLogEntry+64 {
		t.Fatalf("one entry was not cut: %d", st.Size())
	}
}

func TestBaseName(t *testing.T) {
	for in, want := range map[string]string{`C:\a\Finora.exe`: "Finora.exe", "/a/b/Finora.exe": "Finora.exe", "Finora.exe": "Finora.exe", "": ""} {
		if got := baseName(in); got != want {
			t.Errorf("%q: %q", in, got)
		}
	}
}

func TestApplyUpdateFlagWritesHelperLogForABadPlan(t *testing.T) {
	useHelperLog(t)
	dir := t.TempDir()
	plan := filepath.Join(dir, "apply.json")
	if err := os.WriteFile(plan, []byte("not json"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := runApply(plan); err == nil {
		t.Fatal("a bad plan was accepted")
	}
	raw, err := os.ReadFile(filepath.Join(dir, "helper.log"))
	if err != nil || !strings.Contains(string(raw), "update failed") {
		t.Fatalf("log %q, %v", raw, err)
	}
}

func TestHelperLogHidesHomeFolderAndFolderOfFiles(t *testing.T) {
	useHelperLog(t)
	home := filepath.Join(t.TempDir(), "Jan Jansen")
	t.Setenv("HOME", home)
	t.Setenv("USERPROFILE", home)
	dir := t.TempDir()
	plan := filepath.Join(dir, "apply.json")
	secretFile := filepath.Join(home, "AppData", "Finora", "backup.bak")
	err := applyAndLog(plan, func(string) error {
		return fmt.Errorf("backup: %w", &fs.PathError{Op: "open", Path: secretFile, Err: errors.New("access denied")})
	})
	if err == nil {
		t.Fatal("the error was lost")
	}
	raw, _ := os.ReadFile(filepath.Join(dir, "helper.log"))
	text := string(raw)
	if strings.Contains(text, "Jansen") || strings.Contains(text, "AppData") {
		t.Fatalf("personal folders in the log: %q", text)
	}
	if !strings.Contains(text, "backup: open backup.bak: access denied") {
		t.Fatalf("log %q", text)
	}
	appendHelperLog("working in " + home + "/x")
	raw, _ = os.ReadFile(filepath.Join(dir, "helper.log"))
	if strings.Contains(string(raw), "Jansen") || !strings.Contains(string(raw), "working in ~/x") {
		t.Fatalf("log %q", raw)
	}
}

func TestHelperLogHidesAppDataFoldersTheUpdatesFolderAndEveryJoinedError(t *testing.T) {
	useHelperLog(t)
	home := filepath.Join(t.TempDir(), "Jan Jansen")
	roaming := filepath.Join(home, "AppData", "Roaming")
	local := filepath.Join(home, "AppData", "Local")
	t.Setenv("HOME", home)
	t.Setenv("USERPROFILE", home)
	t.Setenv("APPDATA", roaming)
	t.Setenv("LOCALAPPDATA", local)
	dir := filepath.Join(roaming, "Finora", "updates")
	if err := os.MkdirAll(dir, 0o700); err != nil {
		t.Fatal(err)
	}
	first := &fs.PathError{Op: "open", Path: filepath.Join(local, "Programs", "Finora", "a.dll"), Err: errors.New("access denied")}
	second := &fs.PathError{Op: "rename", Path: filepath.Join(dir, "x.msi"), Err: errors.New("in use")}
	err := applyAndLog(filepath.Join(dir, "apply.json"), func(string) error {
		return fmt.Errorf("update: %w", errors.Join(first, fmt.Errorf("then: %w", second)))
	})
	if err == nil {
		t.Fatal("the error was lost")
	}
	appendHelperLog("copying " + filepath.Join(dir, "x.msi") + " from " + filepath.Join(local, "Temp") + " and " + filepath.Join(home, "AppData", "Other"))
	raw, _ := os.ReadFile(filepath.Join(dir, "helper.log"))
	text := string(raw)
	for _, secret := range []string{"Jansen", "AppData", "Roaming", "Local" + string(filepath.Separator)} {
		if strings.Contains(text, secret) {
			t.Fatalf("%q in the log: %q", secret, text)
		}
	}
	for _, want := range []string{"open a.dll: access denied", "rename x.msi: in use", "<updates>", "<localappdata>"} {
		if !strings.Contains(text, want) {
			t.Fatalf("%q missing from the log: %q", want, text)
		}
	}
}
