package main

// helper.log: the update helper runs without a console (Finora starts it with no output), so what
// goes wrong is written to a small file next to apply.json, where Finora's error message points.

import (
	"fmt"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"runtime/debug"
	"sort"
	"strings"
	"time"
)

const (
	helperLogName = "helper.log"
	// A full log is started again from the top; one entry is cut at maxLogEntry.
	maxHelperLog = 64 << 10
	maxLogEntry  = 4 << 10
)

// helperLogFile is where logf writes; empty until the update starts (then logf only prints).
var helperLogFile string

// helperLogPath is helper.log next to the plan, or in the system's temp folder when the plan's
// folder is not known (a relative path, or a folder that does not exist).
func helperLogPath(planPath string) string {
	dir := filepath.Dir(planPath)
	if st, err := os.Stat(dir); err != nil || !st.IsDir() || !filepath.IsAbs(dir) {
		dir = os.TempDir()
	}
	return filepath.Join(dir, helperLogName)
}

// walkErrors calls visit for err and every error inside it, through single wraps and errors.Join alike.
func walkErrors(err error, visit func(error)) {
	if err == nil {
		return
	}
	visit(err)
	switch e := err.(type) {
	case interface{ Unwrap() []error }:
		for _, inner := range e.Unwrap() {
			walkErrors(inner, visit)
		}
	case interface{ Unwrap() error }:
		walkErrors(e.Unwrap(), visit)
	}
}

// describeErr is err's text with the folders of any file it names left out (only the file's name stays), for every error inside
// it, joined ones too: helper.log is a file people attach to a problem report.
func describeErr(err error) string {
	text := err.Error()
	walkErrors(err, func(e error) {
		switch e := e.(type) {
		case *fs.PathError:
			text = strings.ReplaceAll(text, e.Error(), fmt.Sprintf("%s %s: %v", e.Op, baseName(e.Path), e.Err))
		case *os.LinkError:
			text = strings.ReplaceAll(text, e.Error(), fmt.Sprintf("%s %s %s: %v", e.Op, baseName(e.Old), baseName(e.New), e.Err))
		case *exec.Error:
			text = strings.ReplaceAll(text, e.Error(), fmt.Sprintf("%s: %v", baseName(e.Name), e.Err))
		}
	})
	return text
}

// hiddenFolder is a folder that helper.log writes as a placeholder.
type hiddenFolder struct{ path, name string }

// hiddenFolders: the folders helper.log must not spell out, the longest first so a folder inside another one is named by its own
// placeholder: the updates folder (the folder of the log), the application-data folders and their parents, the user's home.
func hiddenFolders() []hiddenFolder {
	var list []hiddenFolder
	add := func(path, name string) {
		path = strings.TrimRight(path, `/\`)
		if len(path) >= 4 {
			list = append(list, hiddenFolder{path, name})
		}
	}
	if helperLogFile != "" {
		add(filepath.Dir(helperLogFile), "<updates>")
	}
	for _, v := range []struct{ env, name string }{{"APPDATA", "<appdata>"}, {"LOCALAPPDATA", "<localappdata>"}} {
		if dir := os.Getenv(v.env); dir != "" {
			add(dir, v.name)
			add(filepath.Dir(strings.ReplaceAll(dir, `\`, "/")), "<appdata-parent>")
		}
	}
	homes := []string{os.Getenv("USERPROFILE"), os.Getenv("HOME")}
	if home, err := os.UserHomeDir(); err == nil {
		homes = append(homes, home)
	}
	for _, home := range homes {
		add(home, "~")
	}
	sort.SliceStable(list, func(i, j int) bool { return len(list[i].path) > len(list[j].path) })
	return list
}

// hideHome writes the user's folders (the home, the application-data folders and the updates folder) as placeholders: a user
// name is in them.
func hideHome(msg string) string {
	for _, f := range hiddenFolders() {
		for _, variant := range []string{f.path, strings.ReplaceAll(f.path, `\`, "/"), strings.ReplaceAll(f.path, "/", `\`)} {
			msg = strings.ReplaceAll(msg, variant, f.name)
		}
	}
	return msg
}

func logf(format string, args ...any) {
	for i, a := range args {
		if err, ok := a.(error); ok {
			args[i] = describeErr(err)
		}
	}
	msg := fmt.Sprintf(format, args...)
	fmt.Fprintln(os.Stderr, "finora-mcp:", msg)
	appendHelperLog(msg)
}

func appendHelperLog(msg string) {
	if helperLogFile == "" {
		return
	}
	msg = hideHome(msg)
	if len(msg) > maxLogEntry {
		msg = msg[:maxLogEntry] + "…"
	}
	flags := os.O_CREATE | os.O_WRONLY | os.O_APPEND
	if st, err := os.Stat(helperLogFile); err == nil && st.Size() > maxHelperLog {
		flags = os.O_CREATE | os.O_WRONLY | os.O_TRUNC
	}
	f, err := os.OpenFile(helperLogFile, flags, 0o600)
	if err != nil {
		return
	}
	defer f.Close()
	fmt.Fprintf(f, "%s %s\n", time.Now().UTC().Format(time.RFC3339), msg)
}

// applyAndLog runs the update for the plan file and writes whatever goes wrong, a panic included,
// to helper.log. It returns the error so the exit code can say it.
func applyAndLog(planPath string, apply func(string) error) (err error) {
	helperLogFile = helperLogPath(planPath)
	defer func() {
		if r := recover(); r != nil {
			err = fmt.Errorf("panic: %v\n%s", r, debug.Stack())
		}
		if err != nil {
			logf("update failed: %v", err)
		}
	}()
	return apply(planPath)
}
