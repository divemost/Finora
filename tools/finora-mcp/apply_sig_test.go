package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"finora.app/finora-mcp/updsig"
)

func testSigner(t *testing.T) updsig.PrivateKey {
	t.Helper()
	raw, err := os.ReadFile(filepath.Join("updsig", "testdata", "TEST-ONLY.key"))
	if err != nil {
		t.Fatal(err)
	}
	key, err := updsig.ParsePrivateKey(string(raw))
	if err != nil {
		t.Fatal(err)
	}
	return key
}

// resign puts this manifest into the plan, signed by key.
func resign(t *testing.T, p *updatePlan, key updsig.PrivateKey, m updsig.Manifest) {
	t.Helper()
	sig, err := updsig.SignManifest(key, []byte(m.Format()))
	if err != nil {
		t.Fatal(err)
	}
	p.Manifest, p.Signature = m.Format(), string(sig)
}

// The helper holds the keys of its own: a plan is only run when its manifest is signed by them, is for this version, and lists
// the msi with the hash the plan names.
func TestValidatePlanChecksTheSignedManifest(t *testing.T) {
	pl := testPlan(t)
	dir := filepath.Dir(pl.MSI)
	if err := validatePlan(pl, dir); err != nil {
		t.Fatal(err)
	}
	good := updsig.Manifest{Version: "1.2.0", Files: []updsig.File{{Name: baseName(pl.MSI), Size: 10, SHA256: strings.ToLower(pl.SHA256)}}}
	other := strings.Repeat("0", 64)
	otherKey := testSigner(t)
	otherKey.Seed[0] ^= 1
	cases := map[string]func(p *updatePlan){
		"a hash that differs from the manifest's": func(p *updatePlan) { p.SHA256 = other },
		"another version than toVersion":          func(p *updatePlan) { p.ToVersion = "1.2.1" },
		"an msi the manifest does not list": func(p *updatePlan) {
			m := good
			m.Files = []updsig.File{{Name: "Finora-1.2.0-win-arm64.msi", Size: 10, SHA256: good.Files[0].SHA256}}
			resign(t, p, testSigner(t), m)
		},
		"a changed manifest":  func(p *updatePlan) { p.Manifest = strings.Replace(p.Manifest, "1.2.0", "1.2.1", 1) },
		"a changed signature": func(p *updatePlan) { p.Signature = strings.Replace(p.Signature, "RW", "RX", 1) },
		"no manifest":         func(p *updatePlan) { p.Manifest = "" },
		"no signature":        func(p *updatePlan) { p.Signature = "" },
		"the wrong key":       func(p *updatePlan) { resign(t, p, otherKey, good) },
		"a v1 plan":           func(p *updatePlan) { p.V = 1 },
	}
	for name, mutate := range cases {
		p := pl
		mutate(&p)
		err := validatePlan(p, dir)
		if err == nil {
			t.Errorf("%s: accepted", name)
			continue
		}
		if name != "a v1 plan" && !strings.HasPrefix(err.Error(), "plan: signature") {
			t.Errorf("%s: %v", name, err)
		}
	}
}

// Without the test override the helper trusts only keys.txt: none until the owner adds them, and never the test key.
func TestTheBuiltInKeysDoNotTrustTheTestKey(t *testing.T) {
	pl := testPlan(t)
	planKeys = updsig.TrustedKeys
	err := validatePlan(pl, filepath.Dir(pl.MSI))
	if err == nil || !strings.HasPrefix(err.Error(), "plan: signature") {
		t.Fatalf("%v", err)
	}
}

// A refused signature leaves its reason in helper.log and no started file.
func TestAPlanWithABadSignatureLeavesHelperLog(t *testing.T) {
	useHelperLog(t)
	pl := testPlan(t)
	dir := filepath.Dir(pl.MSI)
	pl.Signature = ""
	file := filepath.Join(dir, "apply.json")
	if err := os.WriteFile(file, []byte(planJSON(t, pl)), 0o600); err != nil {
		t.Fatal(err)
	}
	f := &fakePlatform{image: pl.Exe, exits: true, codes: []int{0}}
	var slept []time.Duration
	err := applyAndLog(file, func(path string) error { return applyWith(path, f, testTiming(&slept), startNoWindow) })
	if err == nil {
		t.Fatal("accepted")
	}
	raw, _ := os.ReadFile(filepath.Join(dir, "helper.log"))
	if !strings.Contains(string(raw), "plan: signature") {
		t.Fatalf("log %q", raw)
	}
	if _, err := os.Stat(filepath.Join(dir, startedFile)); err == nil {
		t.Fatal("started was written")
	}
}

func planJSON(t *testing.T, pl updatePlan) string {
	t.Helper()
	raw, err := json.Marshal(pl)
	if err != nil {
		t.Fatal(err)
	}
	return string(raw)
}
