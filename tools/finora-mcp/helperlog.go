package main

// helper.log: the update helper runs without a console (Finora starts it with no output), so what
// goes wrong is written to a small file next to apply.json, where Finora's error message points.

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"runtime/debug"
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

// describeErr is err's text with the folders of any file it names left out (only the file's name stays):
// helper.log is a file people attach to a problem report.
func describeErr(err error) string {
	text := err.Error()
	var pathErr *fs.PathError
	var linkErr *os.LinkError
	var execErr *exec.Error
	switch {
	case errors.As(err, &pathErr):
		text = strings.Replace(text, pathErr.Error(), fmt.Sprintf("%s %s: %v", pathErr.Op, baseName(pathErr.Path), pathErr.Err), 1)
	case errors.As(err, &linkErr):
		text = strings.Replace(text, linkErr.Error(), fmt.Sprintf("%s %s %s: %v", linkErr.Op, baseName(linkErr.Old), baseName(linkErr.New), linkErr.Err), 1)
	case errors.As(err, &execErr):
		text = strings.Replace(text, execErr.Error(), fmt.Sprintf("%s: %v", baseName(execErr.Name), execErr.Err), 1)
	}
	return text
}

// hideHome writes the user's home folder as ~ (a user name is in it).
func hideHome(msg string) string {
	homes := []string{os.Getenv("USERPROFILE"), os.Getenv("HOME")}
	if home, err := os.UserHomeDir(); err == nil {
		homes = append(homes, home)
	}
	for _, home := range homes {
		if len(strings.TrimRight(home, `/\`)) < 4 {
			continue
		}
		home = strings.TrimRight(home, `/\`)
		for _, variant := range []string{home, strings.ReplaceAll(home, `\`, "/"), strings.ReplaceAll(home, "/", `\`)} {
			msg = strings.ReplaceAll(msg, variant, "~")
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
