package updsig

import (
	"bytes"
	"crypto/sha256"
	"encoding/base64"
	"os"
	"strings"
	"testing"
)

const goodManifest = "finora-update 1\nversion 0.31.0\n" +
	"file 1111111111111111111111111111111111111111111111111111111111111111 1048576 Finora-0.31.0-win-x64.msi\n" +
	"file 2222222222222222222222222222222222222222222222222222222222222222 2097152 Finora-0.31.0-x86_64.AppImage\n"

func read(t *testing.T, name string) []byte {
	t.Helper()
	b, err := os.ReadFile("testdata/" + name)
	if err != nil {
		t.Fatal(err)
	}
	return b
}

func testKey(t *testing.T) PrivateKey {
	t.Helper()
	p, err := ParsePrivateKey(string(read(t, "TEST-ONLY.key")))
	if err != nil {
		t.Fatal(err)
	}
	return p
}

// A second key with the test key's id, and a third with another id.
func otherKeys(t *testing.T) (sameID, otherID PrivateKey) {
	t.Helper()
	sameID = testKey(t)
	sameID.Seed = sha256.Sum256([]byte("finora-update-signing TEST-ONLY wrong key"))
	otherID = sameID
	otherID.ID = [idLen]byte{1, 2, 3, 4, 5, 6, 7, 8}
	return sameID, otherID
}

// The fixtures are generated from the test key; the Rust tests read the same files.
func TestGoldenFixturesAreReproducedByteForByte(t *testing.T) {
	test := testKey(t)
	sameID, otherID := otherKeys(t)
	sign := func(p PrivateKey) []byte {
		sig, err := SignManifest(p, []byte(goodManifest))
		if err != nil {
			t.Fatal(err)
		}
		return sig
	}
	want := map[string][]byte{
		"manifest.txt":              []byte(goodManifest),
		"manifest.txt.minisig":      sign(test),
		"wrong-key-same-id.minisig": sign(sameID),
		"unknown-id.minisig":        sign(otherID),
		"TEST-ONLY.pub":             []byte("untrusted comment: TEST-ONLY public key " + KeyIDString(test.ID) + "\n" + test.Public().Format() + "\n"),
	}
	for name, bytesWant := range want {
		if os.Getenv("UPDSIG_REGEN") == "1" {
			if err := os.WriteFile("testdata/"+name, bytesWant, 0o644); err != nil {
				t.Fatal(err)
			}
		}
		if got := read(t, name); !bytes.Equal(got, bytesWant) {
			t.Errorf("%s differs from what the Go signer makes:\n%s\nwant:\n%s", name, got, bytesWant)
		}
	}
}

func goldenKeys(t *testing.T) []Key {
	t.Helper()
	keys, err := ParseKeys(string(read(t, "TEST-ONLY.pub")))
	if err != nil || len(keys) != 1 {
		t.Fatalf("%v %v", keys, err)
	}
	return keys
}

func TestTheGoldenSignatureVerifies(t *testing.T) {
	m, err := Verify(goldenKeys(t), read(t, "manifest.txt"), read(t, "manifest.txt.minisig"))
	if err != nil {
		t.Fatal(err)
	}
	if m.Version != "0.31.0" || len(m.Files) != 2 || m.Files[0].Size != 1048576 {
		t.Fatalf("%+v", m)
	}
	if f, ok := m.Find("Finora-0.31.0-x86_64.AppImage"); !ok || f.Size != 2097152 {
		t.Fatalf("%+v", f)
	}
	if _, ok := m.Find("finora-0.31.0-x86_64.appimage"); ok {
		t.Fatal("Find compares names whole, with case")
	}
	if m.Format() != goodManifest {
		t.Fatalf("Format: %q", m.Format())
	}
}

func TestSignaturesThatMustBeRefused(t *testing.T) {
	keys := goldenKeys(t)
	manifest := read(t, "manifest.txt")
	good := string(read(t, "manifest.txt.minisig"))
	lines := strings.Split(strings.TrimSuffix(good, "\n"), "\n")
	join := func(l ...string) []byte { return []byte(strings.Join(l, "\n") + "\n") }
	rebase := func(line string, edit func(b []byte)) string {
		raw, err := base64.StdEncoding.DecodeString(line)
		if err != nil {
			t.Fatal(err)
		}
		edit(raw)
		return base64.StdEncoding.EncodeToString(raw)
	}
	cases := map[string]struct {
		manifest []byte
		sig      []byte
		want     string
	}{
		"a changed manifest byte":     {append(append([]byte(nil), manifest[:20]...), append([]byte{'9'}, manifest[21:]...)...), []byte(good), "bad signature"},
		"a changed trusted comment":   {manifest, join(lines[0], lines[1], lines[2]+"x", lines[3]), "bad global signature"},
		"a changed untrusted comment": {manifest, join(lines[0]+"x", lines[1], lines[2], lines[3]), ""},
		"the wrong key with the id":   {manifest, read(t, "wrong-key-same-id.minisig"), "bad signature"},
		"an unknown key id":           {manifest, read(t, "unknown-id.minisig"), "unknown key id"},
		"three lines":                 {manifest, join(lines[0], lines[1], lines[2]), "four minisign lines"},
		"five lines":                  {manifest, join(lines[0], lines[1], lines[2], lines[3], lines[3]), "four minisign lines"},
		"an empty file":               {manifest, nil, "line endings"},
		"carriage returns":            {manifest, []byte(strings.ReplaceAll(good, "\n", "\r\n")), "line endings"},
		"no final line feed":          {manifest, []byte(strings.TrimSuffix(good, "\n")), "line endings"},
		"bad base64":                  {manifest, join(lines[0], "!"+lines[1][1:], lines[2], lines[3]), "bad signature line"},
		"a short signature line":      {manifest, join(lines[0], lines[1][:40], lines[2], lines[3]), "bad signature line"},
		"a bad global line":           {manifest, join(lines[0], lines[1], lines[2], lines[3][:40]), "bad global signature line"},
		"the prehashed algorithm": {manifest, join(lines[0], rebase(lines[1], func(b []byte) { b[1] = 'D' }), lines[2], lines[3]),
			"legacy Ed"},
		"no untrusted comment":  {manifest, join("x", lines[1], lines[2], lines[3]), "four minisign lines"},
		"no trusted comment":    {manifest, join(lines[0], lines[1], "x", lines[3]), "four minisign lines"},
		"a control character":   {manifest, join(lines[0], lines[1], lines[2]+"\x01", lines[3]), "bad trusted comment"},
		"a signature of zeroes": {manifest, join(lines[0], rebase(lines[1], func(b []byte) { clear(b[10:]) }), lines[2], lines[3]), "bad signature"},
		"a signature too long":  {manifest, append([]byte(good), bytes.Repeat([]byte("a"), maxSigBytes)...), "too long"},
	}
	for name, c := range cases {
		_, err := Verify(keys, c.manifest, c.sig)
		if name == "a changed untrusted comment" {
			if err != nil {
				t.Errorf("%s: the untrusted comment is not signed, but %v", name, err)
			}
			continue
		}
		if err == nil || !strings.Contains(err.Error(), c.want) {
			t.Errorf("%s: %v, want %q", name, err, c.want)
		}
	}
	if _, err := Verify(nil, manifest, []byte(good)); err == nil || !strings.Contains(err.Error(), "no trusted key") {
		t.Errorf("no keys: %v", err)
	}
}

func TestAGoodSignatureOverABadManifestIsRefused(t *testing.T) {
	test := testKey(t)
	bad := []byte("finora-update 1\nversion 1.0\n")
	sig, err := Sign(test, bad, "x")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := Verify(goldenKeys(t), bad, sig); err == nil || !strings.Contains(err.Error(), "version") {
		t.Fatalf("%v", err)
	}
	if _, err := SignManifest(test, bad); err == nil {
		t.Fatal("SignManifest signed a bad manifest")
	}
	if _, err := Sign(test, bad, "a\nb"); err == nil {
		t.Fatal("a trusted comment with a line feed")
	}
}

func TestManifestGrammar(t *testing.T) {
	h := strings.Repeat("a", 64)
	file := "file " + h + " 10 a.msi\n"
	head := "finora-update 1\nversion 1.2.3\n"
	if m, err := ParseManifest([]byte(head + file)); err != nil || m.Files[0] != (File{Name: "a.msi", Size: 10, SHA256: h}) {
		t.Fatalf("%+v %v", m, err)
	}
	many := head
	for i := 0; i < 64; i++ {
		many += "file " + h + " 10 f" + strings.Repeat("x", i) + ".msi\n"
	}
	if _, err := ParseManifest([]byte(many)); err != nil {
		t.Fatalf("64 files: %v", err)
	}
	bad := map[string]string{
		"empty":               "",
		"another product":     "kasboek-update 1\nversion 1.2.3\n" + file,
		"another format":      "finora-update 2\nversion 1.2.3\n" + file,
		"no files":            head,
		"65 files":            many + "file " + h + " 10 last.msi\n",
		"no final LF":         strings.TrimSuffix(head+file, "\n"),
		"CR LF":               strings.ReplaceAll(head+file, "\n", "\r\n"),
		"blank line":          head + "\n" + file,
		"trailing blank line": head + file + "\n",
		"unknown line":        head + file + "note x\n",
		"version first":       "version 1.2.3\nfinora-update 1\n" + file,
		"version two parts":   "finora-update 1\nversion 1.2\n" + file,
		"version four parts":  "finora-update 1\nversion 1.2.3.4\n" + file,
		"version suffix":      "finora-update 1\nversion 1.2.3-beta\n" + file,
		"version v":           "finora-update 1\nversion v1.2.3\n" + file,
		"version leading 0":   "finora-update 1\nversion 1.02.3\n" + file,
		"version empty part":  "finora-update 1\nversion 1..3\n" + file,
		"version spaces":      "finora-update 1\nversion  1.2.3\n" + file,
		"upper case hash":     head + "file " + strings.Repeat("A", 64) + " 10 a.msi\n",
		"short hash":          head + "file " + h[:63] + " 10 a.msi\n",
		"non hex hash":        head + "file " + h[:63] + "g 10 a.msi\n",
		"size zero":           head + "file " + h + " 0 a.msi\n",
		"size leading zero":   head + "file " + h + " 010 a.msi\n",
		"size sign":           head + "file " + h + " +10 a.msi\n",
		"size over 512 MiB":   head + "file " + h + " 536870913 a.msi\n",
		"size huge":           head + "file " + h + " 99999999999999999999 a.msi\n",
		"size not a number":   head + "file " + h + " 1e3 a.msi\n",
		"two spaces":          head + "file " + h + "  10 a.msi\n",
		"tab":                 head + "file\t" + h + " 10 a.msi\n",
		"no name":             head + "file " + h + " 10\n",
		"name with a space":   head + "file " + h + " 10 a b.msi\n",
		"name with a slash":   head + "file " + h + " 10 a/b.msi\n",
		"name dot dot":        head + "file " + h + " 10 ..\n",
		"name not ASCII":      head + "file " + h + " 10 é.msi\n",
		"same name":           head + file + file,
		"same name, case":     head + file + "file " + h + " 10 A.MSI\n",
		"a NUL":               head + file + "\x00\n",
		"too long":            head + file + "#" + strings.Repeat("a", MaxManifestBytes) + "\n",
	}
	for name, text := range bad {
		if _, err := ParseManifest([]byte(text)); err == nil {
			t.Errorf("%s: accepted", name)
		}
	}
	if _, err := ParseManifest([]byte(head + "file " + h + " 536870912 a.msi\n")); err != nil {
		t.Errorf("512 MiB: %v", err)
	}
}

func TestKeys(t *testing.T) {
	r := bytes.NewReader(bytes.Repeat([]byte{7}, 80))
	priv, pub, err := GenerateKey(r)
	if err != nil {
		t.Fatal(err)
	}
	back, err := ParsePrivateKey(priv.Format() + "\n")
	if err != nil || back != priv {
		t.Fatalf("%v", err)
	}
	k, err := ParseKey(pub.Format())
	if err != nil || k.ID != pub.ID || !k.Pub.Equal(pub.Pub) || !strings.HasPrefix(pub.Format(), "RW") {
		t.Fatalf("%v %s", err, pub.Format())
	}
	if KeyIDString([idLen]byte{1, 2, 3, 4, 5, 6, 7, 0xab}) != "AB07060504030201" {
		t.Fatal(KeyIDString([idLen]byte{1, 2, 3, 4, 5, 6, 7, 0xab}))
	}
	for _, bad := range []string{"", "RW", pub.Format()[:50], "RQ" + pub.Format()[2:], pub.Format() + "A", "!" + pub.Format()[1:]} {
		if _, err := ParseKey(bad); err == nil {
			t.Errorf("%q accepted", bad)
		}
	}
	if _, err := ParseKeys("# comment\n\nuntrusted comment: x\n" + pub.Format() + "\nnot a key\n"); err == nil {
		t.Error("a bad line in a key list")
	}
	if _, err := ParsePrivateKey("AAAA"); err == nil {
		t.Error("a short private key")
	}
}

func TestCompareVersions(t *testing.T) {
	for _, c := range []struct {
		a, b string
		want int
	}{{"0.1.0", "0.1.0", 0}, {"0.1.1", "0.1.0", 1}, {"0.1.9", "0.1.10", -1}, {"0.2.0", "0.1.99", 1}, {"1.0.0", "0.99.99", 1}, {"0.0.9", "0.1.0", -1}} {
		if got := CompareVersions(c.a, c.b); got != c.want {
			t.Errorf("CompareVersions(%s, %s) = %d, want %d", c.a, c.b, got, c.want)
		}
	}
}
