package main

import (
	"errors"
	"reflect"
	"strings"
	"testing"
	"time"
)

// startNoWindow is a window that "starts" without showing anything (for tests of the whole update).
func startNoWindow(updatePlan) (ui, error) { return &fakeUI{}, nil }

// panicUI is a window that panics in every call.
type panicUI struct{}

func (panicUI) waiting()              { panic("waiting") }
func (panicUI) disconnecting()        { panic("disconnecting") }
func (panicUI) logActivity(string)    { panic("logActivity") }
func (panicUI) installing()           { panic("installing") }
func (panicUI) starting()             { panic("starting") }
func (panicUI) failed(string, string) { panic("failed") }
func (panicUI) close()                { panic("close") }

func TestProgressCurve(t *testing.T) {
	if progressAt(stepWaiting, time.Hour) != 0.1 || progressAt(stepStarting, 0) != 1 {
		t.Fatal("waiting must be 0.1 and starting 1")
	}
	if progressAt(stepInstalling, 0) != 0.1 || progressAt(stepInstalling, -time.Second) != 0.1 {
		t.Fatal("installing starts where waiting ended")
	}
	prev := -1.0
	for ms := 0; ms <= 10*60*1000; ms += 250 {
		p := progressAt(stepInstalling, time.Duration(ms)*time.Millisecond)
		if p < prev {
			t.Fatalf("went back at %d ms: %v < %v", ms, p, prev)
		}
		if p < 0 || p > 0.9 {
			t.Fatalf("out of range at %d ms: %v", ms, p)
		}
		prev = p
	}
	if p := progressAt(stepInstalling, 40*time.Second); p < 0.8 || p > 0.9 {
		t.Fatalf("after the expected 40 s it should be near the end of its range, got %v", p)
	}
	if progressAt(stepInstalling, 5*time.Second) != progressAt(stepInstalling, 5*time.Second) || progressAt(stepInstalling, 5*time.Second) >= progressAt(stepInstalling, 6*time.Second) {
		t.Fatal("same input, same output; and it keeps moving while installing")
	}
	if progressAt(stepFailed, time.Second) < 0 {
		t.Fatal("negative")
	}
}

func TestModelNeverGoesBackAndFailureStays(t *testing.T) {
	t0 := time.Now()
	m := uiModel{step: stepWaiting, text: "w", since: t0}
	m = m.to(stepInstalling, "i", t0.Add(time.Second))
	if m.step != stepInstalling || m.since != t0.Add(time.Second) {
		t.Fatalf("%+v", m)
	}
	// The same step again changes the text, not the clock.
	m = m.to(stepInstalling, "i2", t0.Add(5*time.Second))
	if m.text != "i2" || m.since != t0.Add(time.Second) {
		t.Fatalf("%+v", m)
	}
	at := t0.Add(20 * time.Second)
	before := m.progress(at)
	m = m.to(stepFailed, "failed", at)
	if m.progress(at.Add(time.Hour)) != before {
		t.Fatalf("a failed bar must stay where it was: %v vs %v", m.progress(at.Add(time.Hour)), before)
	}
	m = m.to(stepStarting, "starting", at.Add(time.Second))
	if m.step != stepFailed || m.text != "failed" {
		t.Fatalf("starting replaced the message: %+v", m)
	}
}

func TestEaseTowardIsMonotonicAndLands(t *testing.T) {
	shown := 0.0
	for i := 0; i < 200; i++ {
		next := easeToward(shown, 0.9)
		if next < shown || next > 0.9 {
			t.Fatalf("step %d: %v -> %v", i, shown, next)
		}
		shown = next
	}
	if shown != 0.9 {
		t.Fatalf("did not arrive: %v", shown)
	}
	if easeToward(0.8, 0.5) != 0.8 {
		t.Fatal("went back")
	}
}

func TestShinePosStaysInItsRange(t *testing.T) {
	for ms := 0; ms < 5000; ms += 7 {
		if p := shinePos(time.Duration(ms) * time.Millisecond); p < -1 || p > 2.6 {
			t.Fatalf("%d ms: %v", ms, p)
		}
	}
	if shinePos(0) != -1 || shinePos(shineCycle) != -1 {
		t.Fatal("a cycle starts fully to the left")
	}
}

func TestPaletteFollowsTheTheme(t *testing.T) {
	// splash.html: --bg #fafaf8 / #0e110f, --accent #15803d / #3fcf8e. COLORREF is 0x00BBGGRR.
	if p := paletteFor("light"); p.bg != 0xf8fafa || p.accent != 0x3d8015 {
		t.Fatalf("light %+v", p)
	}
	if p := paletteFor("dark"); p.bg != 0x0f110e || p.accent != 0x8ecf3f {
		t.Fatalf("dark %+v", p)
	}
	for _, theme := range []string{"", "system", "nonsense"} {
		if paletteFor(theme) != lightPalette {
			t.Errorf("%q should be light", theme)
		}
	}
	if blend(0x123456, 0) != 0x123456 || blend(0x123456, 1) != 0xffffff {
		t.Fatal("blend ends")
	}
}

func TestPlanTexts(t *testing.T) {
	pl := updatePlan{ToVersion: "1.2.0"}
	for k, want := range map[textKey]string{
		textWaiting:    "Waiting for Finora to close…",
		textInstalling: "Installing Finora 1.2.0…",
		textStarting:   "Starting Finora…",
		textFailed:     "The update could not be installed. Finora is starting again.",
		textCancelled:  "The update was cancelled. Finora is starting again.",
		textNotClosed:  "Finora did not close in time, so the update was not installed. Finora is opening again.",
	} {
		if got := pl.text(k); got != want {
			t.Errorf("empty plan, %d: %q, want %q", k, got, want)
		}
	}
	pl.Texts.Installing = "Finora {{version}} wordt geïnstalleerd… ({version})"
	pl.Texts.Failed = "   "
	if got := pl.text(textInstalling); got != "Finora 1.2.0 wordt geïnstalleerd… (1.2.0)" {
		t.Fatalf("%q", got)
	}
	if !strings.HasPrefix(pl.text(textFailed), "The update could not") {
		t.Fatal("a blank text must fall back")
	}
	pl.Texts.Starting = "Finora wordt gestart…"
	if pl.text(textStarting) != "Finora wordt gestart…" {
		t.Fatal("no placeholder: unchanged")
	}
	pl.ToVersion = ""
	if got := pl.text(textInstalling); strings.Contains(got, "{") || strings.Contains(got, "  ") {
		t.Fatalf("no version: %q", got)
	}
}

// The three tests below run the whole update with a fake platform and a fake window.

func TestWindowThatWorksMeansSilentMsiexec(t *testing.T) {
	pl := testPlan(t)
	f := &fakePlatform{image: pl.Exe, exits: true, codes: []int{0}}
	u := &fakeUI{}
	if err := applyPlan(f, pl, testTiming(new([]time.Duration)), func(updatePlan) (ui, error) { return u, nil }, openFinora(f, pl.PID)); err != nil {
		t.Fatal(err)
	}
	if want := [][]string{{"/i", pl.MSI, "/qn", "/norestart", "/l*v", pl.Log}}; !reflect.DeepEqual(f.msiexecRuns, want) {
		t.Fatalf("msiexec %v, want %v", f.msiexecRuns, want)
	}
	if !reflect.DeepEqual(u.events, []string{"waiting", "installing", "starting", "close"}) {
		t.Fatalf("ui %v", u.events)
	}
}

func TestWindowThatFailsToStartMeansWindowsInstallerShowsItsOwn(t *testing.T) {
	failures := map[string]uiStarter{
		"error":    func(updatePlan) (ui, error) { return nil, errors.New("no desktop") },
		"nil":      func(updatePlan) (ui, error) { return nil, nil },
		"panicked": func(updatePlan) (ui, error) { panic("boom") },
	}
	for name, start := range failures {
		t.Run(name, func(t *testing.T) {
			pl := testPlan(t)
			f := &fakePlatform{image: pl.Exe, exits: true, codes: []int{0}}
			if err := applyPlan(f, pl, testTiming(new([]time.Duration)), start, openFinora(f, pl.PID)); err != nil {
				t.Fatal(err)
			}
			if want := [][]string{{"/i", pl.MSI, "/passive", "/norestart", "/l*v", pl.Log}}; !reflect.DeepEqual(f.msiexecRuns, want) {
				t.Fatalf("msiexec %v, want %v", f.msiexecRuns, want)
			}
			if len(f.started) != 1 {
				t.Fatal("Finora was not opened again")
			}
		})
	}
}

func TestPanickingWindowDoesNotStopInstallOrRelaunch(t *testing.T) {
	for _, code := range []int{0, 1603, 1602} {
		pl := testPlan(t)
		f := &fakePlatform{image: pl.Exe, exits: true, codes: []int{code}}
		if err := applyPlan(f, pl, testTiming(new([]time.Duration)), func(updatePlan) (ui, error) { return panicUI{}, nil }, openFinora(f, pl.PID)); err != nil {
			t.Fatal(err)
		}
		if len(f.msiexecRuns) != 1 || len(f.started) != 1 {
			t.Fatalf("code %d: ran %v, started %v", code, f.msiexecRuns, f.started)
		}
		if r := readResult(t, pl); r.Code != code {
			t.Fatalf("result %+v", r)
		}
	}
}

func TestPanickingWindowStillAllowsTheChecksumAndNotClosedPaths(t *testing.T) {
	pl := testPlan(t)
	f := &fakePlatform{image: pl.Exe, exits: false, codes: []int{0}}
	if err := applyPlan(f, pl, testTiming(new([]time.Duration)), func(updatePlan) (ui, error) { return panicUI{}, nil }, openFinora(f, pl.PID)); err == nil {
		t.Fatal("expected an error")
	}
	if r := readResult(t, pl); r.Outcome != "not_closed" {
		t.Fatalf("result %+v", r)
	}
}

func TestFailureShowsWhereToLookWithItsCode(t *testing.T) {
	var pl updatePlan
	pl.Texts.FailedNext = "Finora opens again (code {{code}})."
	at := time.Now()
	m := uiModel{}.to(stepInstalling, "i", at).to(stepFailed, "failed", at.Add(time.Second)).withCode("UPD-024")
	if v := m.viewAt(at.Add(2*time.Second), pl); v.detail != "Finora opens again (code UPD-024)." || v.text != "failed" {
		t.Fatalf("%+v", v)
	}
	// Without a code (an outcome the plan has none for) there is no last line; nor while nothing failed.
	if v := (uiModel{}.to(stepFailed, "failed", at)).viewAt(at, pl); v.detail != "" {
		t.Fatalf("%+v", v)
	}
	if v := (uiModel{}.to(stepWaiting, "w", at)).withCode("UPD-024").viewAt(at, pl); v.detail != "" {
		t.Fatalf("%+v", v)
	}
	// The English text is used when the plan has none, and a failure is on screen longer than 5 seconds.
	if got := (updatePlan{}).failedNext("UPD-018"); !strings.Contains(got, "UPD-018") || strings.Contains(got, "{{") {
		t.Fatal(got)
	}
	if failedShown <= 5*time.Second {
		t.Fatal(failedShown)
	}
}
