package main

import (
	"bytes"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"finora.app/finora-mcp/updsig"
)

func do(t *testing.T, env map[string]string, args ...string) (int, string) {
	t.Helper()
	var out, errOut bytes.Buffer
	code := run(args, &out, &errOut, func(k string) string { return env[k] })
	return code, out.String() + errOut.String()
}

func must(t *testing.T, env map[string]string, args ...string) string {
	t.Helper()
	code, out := do(t, env, args...)
	if code != 0 {
		t.Fatalf("%v: exit %d: %s", args, code, out)
	}
	return out
}

// The chain the release workflow runs, with a throwaway key: keygen, manifest, sign, verify, and a tampered copy fails.
func TestTheReleaseChain(t *testing.T) {
	dir := t.TempDir()
	rel := filepath.Join(dir, "release")
	if err := os.Mkdir(rel, 0o755); err != nil {
		t.Fatal(err)
	}
	for name, body := range map[string]string{"Finora-1.2.3-win-x64.msi": "msi bytes", "finora_1.2.3_amd64.deb": "deb bytes"} {
		if err := os.WriteFile(filepath.Join(rel, name), []byte(body), 0o644); err != nil {
			t.Fatal(err)
		}
	}
	key, pub := filepath.Join(dir, "k.key"), filepath.Join(dir, "k.pub")
	must(t, nil, "keygen", "-out", key, "-pub", pub)
	if st, err := os.Stat(key); err != nil || st.Mode().Perm() != 0o600 && os.PathSeparator == '/' {
		t.Fatalf("private key mode: %v %v", st, err)
	}
	if code, _ := do(t, nil, "keygen", "-out", key); code == 0 {
		t.Fatal("keygen overwrote a key")
	}
	man, sig := filepath.Join(rel, updsig.ManifestName), filepath.Join(rel, updsig.SignatureName)
	files := []string{filepath.Join(rel, "finora_1.2.3_amd64.deb"), filepath.Join(rel, "Finora-1.2.3-win-x64.msi")}
	must(t, nil, append([]string{"manifest", "-version", "1.2.3", "-out", man}, files...)...)
	text, _ := os.ReadFile(man)
	if !strings.HasPrefix(string(text), "finora-update 1\nversion 1.2.3\nfile ") || strings.Count(string(text), "\n") != 4 {
		t.Fatalf("%q", text)
	}
	// The key is not in keys.txt: refused unless allowed.
	if code, out := do(t, nil, "sign", "-manifest", man, "-out", sig, "-key", key); code == 0 || !strings.Contains(out, "keys.txt") {
		t.Fatalf("an untrusted key signed: %d %s", code, out)
	}
	must(t, nil, "sign", "-manifest", man, "-out", sig, "-key", key, "-allow-untrusted")
	must(t, nil, "verify", "-manifest", man, "-sig", sig, "-pub", pub, "-dir", rel)
	// The same key from the environment.
	raw, _ := os.ReadFile(key)
	sig2 := filepath.Join(dir, "env.minisig")
	must(t, map[string]string{keyEnv: string(raw)}, "sign", "-manifest", man, "-out", sig2, "-allow-untrusted")
	a, _ := os.ReadFile(sig)
	b, _ := os.ReadFile(sig2)
	if !bytes.Equal(a, b) {
		t.Fatal("signing is deterministic")
	}
	// The built-in keys do not know this key.
	if code, _ := do(t, nil, "verify", "-manifest", man, "-sig", sig); code == 0 {
		t.Fatal("a throwaway key verified against the built-in keys")
	}
	// Tampered files and manifests fail.
	if err := os.WriteFile(files[0], []byte("changed"), 0o644); err != nil {
		t.Fatal(err)
	}
	if code, out := do(t, nil, "verify", "-manifest", man, "-sig", sig, "-pub", pub, "-dir", rel); code == 0 || !strings.Contains(out, "does not match") {
		t.Fatalf("%d %s", code, out)
	}
	if err := os.WriteFile(man, append([]byte(nil), bytes.Replace(text, []byte("1.2.3"), []byte("1.2.4"), 1)...), 0o644); err != nil {
		t.Fatal(err)
	}
	if code, _ := do(t, nil, "verify", "-manifest", man, "-sig", sig, "-pub", pub); code == 0 {
		t.Fatal("a changed manifest verified")
	}
}

func TestUsageErrors(t *testing.T) {
	for _, args := range [][]string{nil, {"nope"}, {"keygen"}, {"manifest", "-version", "1.2.3"}, {"manifest", "-version", "1.2", "/etc/hostname"}, {"sign", "-manifest", "/nonexistent"}, {"verify", "-manifest", "/nonexistent"}} {
		if code, _ := do(t, nil, args...); code == 0 {
			t.Errorf("%v succeeded", args)
		}
	}
}

// verify -version, -newer-than and -dir -exact: the checks the release workflow adds around the signature.
func TestVerifyReleaseRules(t *testing.T) {
	dir := t.TempDir()
	rel := filepath.Join(dir, "release")
	if err := os.Mkdir(rel, 0o755); err != nil {
		t.Fatal(err)
	}
	installer := filepath.Join(rel, "Finora-0.2.0-linux-x64.tar.gz")
	if err := os.WriteFile(installer, []byte("bytes"), 0o644); err != nil {
		t.Fatal(err)
	}
	key, pub := filepath.Join(dir, "k.key"), filepath.Join(dir, "k.pub")
	must(t, nil, "keygen", "-out", key, "-pub", pub)
	man, sig := filepath.Join(rel, updsig.ManifestName), filepath.Join(rel, updsig.SignatureName)
	must(t, nil, "manifest", "-version", "0.2.0", "-out", man, installer)
	must(t, nil, "sign", "-allow-untrusted", "-key", key, "-manifest", man, "-out", sig)
	base := []string{"verify", "-manifest", man, "-sig", sig, "-pub", pub, "-dir", rel}
	with := func(extra ...string) []string { return append(append([]string(nil), base...), extra...) }

	must(t, nil, with("-version", "0.2.0", "-newer-than", "0.1.9", "-exact")...)
	for name, args := range map[string][]string{
		"wrong version":    with("-version", "0.2.1"),
		"same version":     with("-newer-than", "0.2.0"),
		"downgrade":        with("-newer-than", "0.3.0"),
		"bad version flag": with("-version", "v0.2.0"),
		"exact no dir":     {"verify", "-manifest", man, "-sig", sig, "-pub", pub, "-exact"},
		"extra no exact":   with("-extra", "SHA256SUMS.txt"),
	} {
		if code, out := do(t, nil, args...); code == 0 {
			t.Errorf("%s was accepted: %s", name, out)
		}
	}
	// A file the manifest does not list, a subfolder and a link are refused by -exact, an -extra name is allowed.
	stray := filepath.Join(rel, "SHA256SUMS.txt")
	if err := os.WriteFile(stray, []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}
	if code, out := do(t, nil, with("-exact")...); code == 0 || !strings.Contains(out, "SHA256SUMS.txt") {
		t.Fatalf("a stray file was accepted: %d %s", code, out)
	}
	must(t, nil, with("-exact", "-extra", "SHA256SUMS.txt")...)
	must(t, nil, with()...) // without -exact a stray file is not looked at
	if err := os.Mkdir(filepath.Join(rel, "sub"), 0o755); err != nil {
		t.Fatal(err)
	}
	if code, _ := do(t, nil, with("-exact", "-extra", "SHA256SUMS.txt")...); code == 0 {
		t.Fatal("a subfolder was accepted")
	}
}
