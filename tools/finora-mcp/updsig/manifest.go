// Package updsig is the signed update manifest of Finora: the manifest grammar, the minisign file format (legacy Ed25519
// algorithm) and the keys the app trusts. The Rust side (rust/crates/kb-update/src/signature.rs) implements the same format
// and reads the same keys.txt and test fixtures; the golden fixtures in testdata/ keep the two in step.
//
// The manifest is the only authority: the signature's trusted comment is checked as part of the signature but never read.
package updsig

import (
	"errors"
	"fmt"
	"strconv"
	"strings"
)

const (
	// ManifestName and SignatureName are the names of the two release assets.
	ManifestName  = "finora-update.txt"
	SignatureName = "finora-update.txt.minisig"

	// Magic is the first line of a manifest. It names the product, so a manifest of another app can never pass as this one's.
	Magic = "finora-update 1"
	// MaxManifestBytes, MaxFiles and MaxFileBytes bound what a manifest may say.
	MaxManifestBytes = 64 * 1024
	MaxFiles         = 64
	MaxFileBytes     = 512 * 1024 * 1024
)

// File is one line of a manifest.
type File struct {
	Name   string
	Size   int64
	SHA256 string
}

// Manifest is a parsed manifest.
type Manifest struct {
	Version string
	Files   []File
}

// Find is the entry with exactly this name.
func (m Manifest) Find(name string) (File, bool) {
	for _, f := range m.Files {
		if f.Name == name {
			return f, true
		}
	}
	return File{}, false
}

// Format is the manifest's text: ASCII, LF endings, a final LF.
func (m Manifest) Format() string {
	var b strings.Builder
	b.WriteString(Magic + "\nversion " + m.Version + "\n")
	for _, f := range m.Files {
		fmt.Fprintf(&b, "file %s %d %s\n", f.SHA256, f.Size, f.Name)
	}
	return b.String()
}

// SafeAssetName is the rule for release file names, as in kb-update's safe_asset_name: letters, digits, dot, dash and
// underscore only, and not "." or "..".
func SafeAssetName(name string) bool {
	if name == "" || name == "." || name == ".." {
		return false
	}
	for i := 0; i < len(name); i++ {
		c := name[i]
		ok := c >= '0' && c <= '9' || c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c == '.' || c == '-' || c == '_'
		if !ok {
			return false
		}
	}
	return true
}

func isDigits(s string) bool {
	if s == "" {
		return false
	}
	for i := 0; i < len(s); i++ {
		if s[i] < '0' || s[i] > '9' {
			return false
		}
	}
	return true
}

// plainNumber: ASCII digits without a leading zero (a lone 0 is fine), at most nine of them.
func plainNumber(s string) bool {
	return isDigits(s) && len(s) <= 9 && (s == "0" || s[0] != '0')
}

// ValidVersion is a plain x.y.z.
func ValidVersion(v string) bool {
	parts := strings.Split(v, ".")
	if len(parts) != 3 {
		return false
	}
	for _, p := range parts {
		if !plainNumber(p) {
			return false
		}
	}
	return true
}

// CompareVersions orders two valid x.y.z versions numerically: -1, 0 or 1. Both must pass ValidVersion.
func CompareVersions(a, b string) int {
	pa, pb := strings.Split(a, "."), strings.Split(b, ".")
	for i := 0; i < 3; i++ {
		x, _ := strconv.Atoi(pa[i])
		y, _ := strconv.Atoi(pb[i])
		switch {
		case x < y:
			return -1
		case x > y:
			return 1
		}
	}
	return 0
}

func isLowerHex64(s string) bool {
	if len(s) != 64 {
		return false
	}
	for i := 0; i < len(s); i++ {
		c := s[i]
		if !(c >= '0' && c <= '9' || c >= 'a' && c <= 'f') {
			return false
		}
	}
	return true
}

// ParseManifest reads a manifest and refuses everything the grammar does not allow:
//
//	finora-update 1
//	version 0.31.0
//	file <64 lowercase hex> <size, 1..=512 MiB> <name>
//
// ASCII only, LF line endings, a final LF, at most 64 KiB, 1 to 64 file lines, plain names that are unique ignoring case.
func ParseManifest(text []byte) (Manifest, error) {
	var m Manifest
	if len(text) > MaxManifestBytes {
		return m, errors.New("manifest: too long")
	}
	for _, c := range text {
		if c >= 0x80 || c == '\r' || c == 0 {
			return m, errors.New("manifest: not plain ASCII with LF line endings")
		}
	}
	s := string(text)
	if !strings.HasSuffix(s, "\n") {
		return m, errors.New("manifest: no final line feed")
	}
	lines := strings.Split(strings.TrimSuffix(s, "\n"), "\n")
	if lines[0] != Magic {
		return m, errors.New("manifest: not a Finora update manifest")
	}
	if len(lines) < 2 || !strings.HasPrefix(lines[1], "version ") || !ValidVersion(lines[1][len("version "):]) {
		return m, errors.New("manifest: bad version line")
	}
	m.Version = lines[1][len("version "):]
	seen := map[string]bool{}
	for _, line := range lines[2:] {
		fields := strings.Split(line, " ")
		if len(fields) != 4 || fields[0] != "file" {
			return m, errors.New("manifest: bad line")
		}
		if !isLowerHex64(fields[1]) {
			return m, errors.New("manifest: bad checksum")
		}
		size, _ := strconv.ParseInt(fields[2], 10, 64)
		if !plainNumber(fields[2]) || size < 1 || size > MaxFileBytes {
			return m, errors.New("manifest: bad size")
		}
		name := fields[3]
		if !SafeAssetName(name) {
			return m, errors.New("manifest: unsafe file name")
		}
		if seen[strings.ToLower(name)] {
			return m, errors.New("manifest: file listed twice")
		}
		seen[strings.ToLower(name)] = true
		m.Files = append(m.Files, File{Name: name, Size: size, SHA256: fields[1]})
	}
	if len(m.Files) == 0 || len(m.Files) > MaxFiles {
		return m, errors.New("manifest: needs 1 to 64 files")
	}
	return m, nil
}
