package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// A plan for another program than finora.exe must be refused, whatever the case: the Rust side builds plans for
// finora.exe only, and the old Electron app's name is not an installed Finora.
func TestValidatePlanAcceptsFinoraExeInAnyCaseAndRefusesKasboekExe(t *testing.T) {
	pl := testPlan(t)
	dir := filepath.Dir(pl.MSI)
	for _, name := range []string{"finora.exe", "FINORA.EXE", "Finora.exe"} {
		p := pl
		p.Exe = filepath.Join(dir, name)
		if err := os.WriteFile(p.Exe, nil, 0o700); err != nil {
			t.Fatal(err)
		}
		if err := validatePlan(p, dir); err != nil {
			t.Errorf("%s refused: %v", name, err)
		}
	}
	p := pl
	p.Exe = filepath.Join(dir, "Kasboek.exe")
	if err := os.WriteFile(p.Exe, nil, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := validatePlan(p, dir); err == nil || !strings.Contains(err.Error(), "not Finora") {
		t.Fatalf("Kasboek.exe: %v", err)
	}
}

// The helper runs without a console: a refused plan must leave helper.log next to apply.json.
func TestARefusedPlanLeavesHelperLogAndNoStartedFile(t *testing.T) {
	useHelperLog(t)
	pl := testPlan(t)
	dir := filepath.Dir(pl.MSI)
	pl.Exe = filepath.Join(dir, "Kasboek.exe")
	if err := os.WriteFile(pl.Exe, nil, 0o700); err != nil {
		t.Fatal(err)
	}
	file := filepath.Join(dir, "apply.json")
	raw, _ := json.Marshal(pl)
	if err := os.WriteFile(file, raw, 0o600); err != nil {
		t.Fatal(err)
	}
	f := &fakePlatform{image: pl.Exe, exits: true, codes: []int{0}}
	err := applyAndLog(file, func(path string) error { return applyWith(path, f, testTiming(new([]time.Duration)), startNoWindow) })
	if err == nil {
		t.Fatal("a plan for Kasboek.exe was accepted")
	}
	raw, rerr := os.ReadFile(filepath.Join(dir, "helper.log"))
	if rerr != nil || !strings.Contains(string(raw), "plan: not Finora") {
		t.Fatalf("log %q, %v", raw, rerr)
	}
	if _, err := os.Stat(filepath.Join(dir, startedFile)); err == nil {
		t.Fatal("started was written for a refused plan")
	}
}
