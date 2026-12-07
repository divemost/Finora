// finora-sign makes and checks the signed update manifest of a Finora release (see docs/release-signing.md). It is a
// release tool: it is not part of the app or of the helper, and `go build .` in tools/finora-mcp does not build it.
//
//	finora-sign keygen   -out finora-update.key [-pub finora-update.pub]
//	finora-sign manifest -version 0.31.0 -out finora-update.txt FILE...
//	finora-sign sign     -manifest finora-update.txt -out finora-update.txt.minisig [-key FILE] [-allow-untrusted]
//	finora-sign verify   -manifest finora-update.txt -sig finora-update.txt.minisig [-pub FILE] [-dir DIR [-exact [-extra NAME,...]]]
//	                     [-version x.y.z] [-newer-than x.y.z]
package main

import (
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strings"

	"finora.app/finora-mcp/updsig"
)

// keyEnv holds the private key when sign gets no -key file (the release workflow passes the secret this way).
const keyEnv = "FINORA_UPDATE_SIGNING_KEY"

func main() {
	os.Exit(run(os.Args[1:], os.Stdout, os.Stderr, os.Getenv))
}

func run(args []string, stdout, stderr io.Writer, getenv func(string) string) int {
	if len(args) == 0 {
		fmt.Fprintln(stderr, "usage: finora-sign keygen|manifest|sign|verify [flags]")
		return 2
	}
	fs := flag.NewFlagSet("finora-sign "+args[0], flag.ContinueOnError)
	fs.SetOutput(stderr)
	var err error
	switch args[0] {
	case "keygen":
		err = keygen(fs, args[1:], stdout)
	case "manifest":
		err = manifest(fs, args[1:], stdout)
	case "sign":
		err = sign(fs, args[1:], stdout, getenv)
	case "verify":
		err = verify(fs, args[1:], stdout)
	default:
		fmt.Fprintf(stderr, "finora-sign: unknown command %q\n", args[0])
		return 2
	}
	switch {
	case err == nil:
		return 0
	case errors.Is(err, flag.ErrHelp):
		return 2
	}
	fmt.Fprintln(stderr, "finora-sign:", err)
	return 1
}

// writeNew writes a file that must not exist yet, with these permissions.
func writeNew(path string, data []byte, mode os.FileMode) error {
	f, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, mode)
	if err != nil {
		return err
	}
	if _, err := f.Write(data); err != nil {
		f.Close()
		return err
	}
	return f.Close()
}

func keygen(fs *flag.FlagSet, args []string, stdout io.Writer) error {
	out := fs.String("out", "", "private key file to create (mode 0600; an existing file is never overwritten)")
	pubOut := fs.String("pub", "", "public key file to create (default: the private file's name + .pub)")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if *out == "" || fs.NArg() != 0 {
		return errors.New("keygen needs -out FILE")
	}
	if *pubOut == "" {
		*pubOut = *out + ".pub"
	}
	priv, pub, err := updsig.NewKey()
	if err != nil {
		return err
	}
	if err := writeNew(*out, []byte(priv.Format()+"\n"), 0o600); err != nil {
		return err
	}
	id := updsig.KeyIDString(pub.ID)
	if err := writeNew(*pubOut, []byte("untrusted comment: finora update public key "+id+"\n"+pub.Format()+"\n"), 0o644); err != nil {
		return err
	}
	fmt.Fprintf(stdout, "key id:     %s\npublic key: %s\nprivate key written to %s (keep it secret and back it up offline)\n", id, pub.Format(), *out)
	if runtime.GOOS == "windows" {
		fmt.Fprintln(stdout, "warning: on Windows the file mode 0600 is not applied; make sure only you can read the private key file, or run keygen on Linux or macOS")
	}
	return nil
}

func hashFile(path string) (sum string, size int64, err error) {
	f, err := os.Open(path)
	if err != nil {
		return "", 0, err
	}
	defer f.Close()
	st, err := f.Stat()
	if err != nil {
		return "", 0, err
	}
	if !st.Mode().IsRegular() {
		return "", 0, fmt.Errorf("%s is not a regular file", path)
	}
	h := sha256.New()
	n, err := io.Copy(h, f)
	if err != nil {
		return "", 0, err
	}
	return hex.EncodeToString(h.Sum(nil)), n, nil
}

func manifest(fs *flag.FlagSet, args []string, stdout io.Writer) error {
	version := fs.String("version", "", "the release version, x.y.z")
	out := fs.String("out", updsig.ManifestName, "manifest file to write")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if fs.NArg() == 0 {
		return errors.New("manifest needs the release files to list")
	}
	m := updsig.Manifest{Version: *version}
	for _, path := range fs.Args() {
		sum, size, err := hashFile(path)
		if err != nil {
			return err
		}
		m.Files = append(m.Files, updsig.File{Name: filepath.Base(path), Size: size, SHA256: sum})
	}
	sort.Slice(m.Files, func(i, j int) bool { return m.Files[i].Name < m.Files[j].Name })
	text := m.Format()
	if _, err := updsig.ParseManifest([]byte(text)); err != nil {
		return err
	}
	if err := os.WriteFile(*out, []byte(text), 0o644); err != nil {
		return err
	}
	fmt.Fprintf(stdout, "%s: version %s, %d files\n", *out, m.Version, len(m.Files))
	return nil
}

func sign(fs *flag.FlagSet, args []string, stdout io.Writer, getenv func(string) string) error {
	manifestFile := fs.String("manifest", updsig.ManifestName, "manifest file to sign")
	out := fs.String("out", "", "signature file to write (default: the manifest's name + .minisig)")
	keyFile := fs.String("key", "", "private key file (default: the environment variable "+keyEnv+")")
	untrusted := fs.Bool("allow-untrusted", false, "sign with a key that is not in keys.txt (throwaway keys of the CI test only)")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if *out == "" {
		*out = *manifestFile + ".minisig"
	}
	keyText := getenv(keyEnv)
	if *keyFile != "" {
		raw, err := os.ReadFile(*keyFile)
		if err != nil {
			return err
		}
		keyText = string(raw)
	}
	priv, err := updsig.ParsePrivateKey(keyText)
	if err != nil {
		return err
	}
	text, err := os.ReadFile(*manifestFile)
	if err != nil {
		return err
	}
	trusted, err := updsig.TrustedKeys()
	if err != nil {
		return err
	}
	if !*untrusted && !contains(trusted, priv.Public()) {
		return fmt.Errorf("the private key (id %s) does not match a public key in keys.txt, so the apps would refuse the release; check the secret (-allow-untrusted is for tests)", updsig.KeyIDString(priv.ID))
	}
	sig, err := updsig.SignManifest(priv, text)
	if err != nil {
		return err
	}
	if _, err := updsig.Verify([]updsig.Key{priv.Public()}, text, sig); err != nil {
		return fmt.Errorf("the new signature does not verify: %w", err)
	}
	if err := os.WriteFile(*out, sig, 0o644); err != nil {
		return err
	}
	fmt.Fprintf(stdout, "%s: signed with key %s\n", *out, updsig.KeyIDString(priv.ID))
	return nil
}

func contains(keys []updsig.Key, k updsig.Key) bool {
	for _, t := range keys {
		if t.ID == k.ID && t.Pub.Equal(k.Pub) {
			return true
		}
	}
	return false
}

func verify(fs *flag.FlagSet, args []string, stdout io.Writer) error {
	manifestFile := fs.String("manifest", updsig.ManifestName, "manifest file")
	sigFile := fs.String("sig", "", "signature file (default: the manifest's name + .minisig)")
	pubFile := fs.String("pub", "", "public key file (default: the keys built into this program, keys.txt)")
	dir := fs.String("dir", "", "folder with the release files: each file of the manifest must be there with its size and hash")
	exact := fs.Bool("exact", false, "with -dir: the folder holds nothing but the manifest's files, the manifest, the signature and the -extra names")
	extra := fs.String("extra", "", "with -exact: comma-separated names that may also be in the folder (for example SHA256SUMS.txt)")
	wantVersion := fs.String("version", "", "the manifest's version must be exactly this x.y.z (the release tag without its v)")
	newerThan := fs.String("newer-than", "", "the manifest's version must be greater than this x.y.z (downgrade and replay check against the previous release)")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if *sigFile == "" {
		*sigFile = *manifestFile + ".minisig"
	}
	if *exact && *dir == "" {
		return errors.New("-exact needs -dir")
	}
	if *extra != "" && !*exact {
		return errors.New("-extra needs -exact")
	}
	for _, v := range []string{*wantVersion, *newerThan} {
		if v != "" && !updsig.ValidVersion(v) {
			return fmt.Errorf("%q is not a version x.y.z", v)
		}
	}
	var keys []updsig.Key
	var err error
	if *pubFile != "" {
		raw, rerr := os.ReadFile(*pubFile)
		if rerr != nil {
			return rerr
		}
		keys, err = updsig.ParseKeys(string(raw))
	} else {
		keys, err = updsig.TrustedKeys()
	}
	if err != nil {
		return err
	}
	text, err := os.ReadFile(*manifestFile)
	if err != nil {
		return err
	}
	sig, err := os.ReadFile(*sigFile)
	if err != nil {
		return err
	}
	m, err := updsig.Verify(keys, text, sig)
	if err != nil {
		return err
	}
	if *wantVersion != "" && m.Version != *wantVersion {
		return fmt.Errorf("the manifest is for version %s, not %s", m.Version, *wantVersion)
	}
	if *newerThan != "" && updsig.CompareVersions(m.Version, *newerThan) <= 0 {
		return fmt.Errorf("the manifest's version %s is not newer than %s", m.Version, *newerThan)
	}
	if *dir != "" {
		if *exact {
			if err := checkExact(*dir, m, []string{*manifestFile, *sigFile}, *extra); err != nil {
				return err
			}
		}
		for _, f := range m.Files {
			sum, size, err := hashFile(filepath.Join(*dir, f.Name))
			if err != nil {
				return err
			}
			if sum != f.SHA256 || size != f.Size {
				return fmt.Errorf("%s does not match the manifest", f.Name)
			}
		}
	}
	fmt.Fprintf(stdout, "ok: version %s, %d files\n", m.Version, len(m.Files))
	return nil
}

// checkExact refuses a folder that holds anything besides the manifest's files, the manifest and the signature (when they are in
// the folder) and the extra names: a stray file would be published with the release without being signed.
func checkExact(dir string, m updsig.Manifest, own []string, extra string) error {
	allowed := map[string]bool{}
	for _, f := range m.Files {
		allowed[f.Name] = true
	}
	absDir, err := filepath.Abs(dir)
	if err != nil {
		return err
	}
	for _, p := range own {
		abs, err := filepath.Abs(p)
		if err != nil {
			return err
		}
		if filepath.Dir(abs) == absDir {
			allowed[filepath.Base(abs)] = true
		}
	}
	for _, name := range strings.Split(extra, ",") {
		if name != "" {
			allowed[name] = true
		}
	}
	entries, err := os.ReadDir(dir)
	if err != nil {
		return err
	}
	for _, e := range entries {
		if !e.Type().IsRegular() {
			return fmt.Errorf("%s is not a regular file", e.Name())
		}
		if !allowed[e.Name()] {
			return fmt.Errorf("%s is in the folder but not in the manifest", e.Name())
		}
	}
	return nil
}
