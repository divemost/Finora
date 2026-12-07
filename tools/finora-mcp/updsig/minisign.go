package updsig

import (
	"crypto/ed25519"
	"crypto/rand"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"strings"
)

// The minisign file format, legacy algorithm "Ed" (Ed25519 over the raw manifest; the prehashed "ED" is refused):
//
//	untrusted comment: <text>
//	base64("Ed" || key id (8 bytes) || signature (64 bytes))
//	trusted comment: <text>
//	base64(global signature (64 bytes) over: signature || trusted comment)
//
// A public key is base64("Ed" || key id || public key (32 bytes)), which starts with "RW". Both signatures are checked; the
// comments are never read.

const (
	idLen         = 8
	maxSigBytes   = 4 * 1024
	untrustedHead = "untrusted comment:"
	trustedHead   = "trusted comment: "
)

// Key is a public key the app trusts.
type Key struct {
	ID  [idLen]byte
	Pub ed25519.PublicKey
}

// PrivateKey is a signing key: a random key id and the Ed25519 seed.
type PrivateKey struct {
	ID   [idLen]byte
	Seed [ed25519.SeedSize]byte
}

var strict = base64.StdEncoding.Strict()

// KeyIDString is the key id the way minisign prints it: the bytes reversed, upper-case hex.
func KeyIDString(id [idLen]byte) string {
	var r [idLen]byte
	for i, b := range id {
		r[idLen-1-i] = b
	}
	return strings.ToUpper(hex.EncodeToString(r[:]))
}

// Format is the public key line, "RW...".
func (k Key) Format() string {
	return strict.EncodeToString(append(append([]byte("Ed"), k.ID[:]...), k.Pub...))
}

// ParseKey reads one public key line.
func ParseKey(line string) (Key, error) {
	var k Key
	raw, err := strict.DecodeString(line)
	if err != nil || len(raw) != 2+idLen+ed25519.PublicKeySize || string(raw[:2]) != "Ed" {
		return k, errors.New("not a minisign public key (legacy Ed)")
	}
	copy(k.ID[:], raw[2:2+idLen])
	k.Pub = ed25519.PublicKey(append([]byte(nil), raw[2+idLen:]...))
	return k, nil
}

// ParseKeys reads a list of public keys: one per line. Blank lines, lines that start with "#" and minisign's own
// "untrusted comment:" lines are skipped.
func ParseKeys(text string) ([]Key, error) {
	var keys []Key
	for _, line := range strings.Split(text, "\n") {
		line = strings.TrimSpace(line)
		if line == "" || strings.HasPrefix(line, "#") || strings.HasPrefix(line, untrustedHead) {
			continue
		}
		k, err := ParseKey(line)
		if err != nil {
			return nil, err
		}
		keys = append(keys, k)
	}
	return keys, nil
}

// GenerateKey makes a new key pair; r is crypto/rand.Reader outside tests.
func GenerateKey(r io.Reader) (PrivateKey, Key, error) {
	var p PrivateKey
	if _, err := io.ReadFull(r, p.ID[:]); err != nil {
		return p, Key{}, err
	}
	if _, err := io.ReadFull(r, p.Seed[:]); err != nil {
		return p, Key{}, err
	}
	return p, p.Public(), nil
}

// NewKey is GenerateKey with the system's random numbers.
func NewKey() (PrivateKey, Key, error) { return GenerateKey(rand.Reader) }

func (p PrivateKey) Public() Key {
	pub := ed25519.NewKeyFromSeed(p.Seed[:]).Public().(ed25519.PublicKey)
	return Key{ID: p.ID, Pub: pub}
}

// Format is the private key file's line: base64(id || seed).
func (p PrivateKey) Format() string {
	return strict.EncodeToString(append(append([]byte(nil), p.ID[:]...), p.Seed[:]...))
}

// ParsePrivateKey reads the line Format wrote (surrounding white space is ignored).
func ParsePrivateKey(text string) (PrivateKey, error) {
	var p PrivateKey
	raw, err := strict.DecodeString(strings.TrimSpace(text))
	if err != nil || len(raw) != idLen+ed25519.SeedSize {
		return p, errors.New("not a Finora update private key")
	}
	copy(p.ID[:], raw[:idLen])
	copy(p.Seed[:], raw[idLen:])
	return p, nil
}

func plainComment(s string) bool {
	for i := 0; i < len(s); i++ {
		if s[i] < 0x20 || s[i] > 0x7e {
			return false
		}
	}
	return true
}

// Sign signs the manifest text. The signature is deterministic: the same key, manifest and comment give the same bytes.
func Sign(p PrivateKey, manifest []byte, trusted string) ([]byte, error) {
	if !plainComment(trusted) {
		return nil, errors.New("the trusted comment must be printable ASCII")
	}
	priv := ed25519.NewKeyFromSeed(p.Seed[:])
	sig := ed25519.Sign(priv, manifest)
	global := ed25519.Sign(priv, append(append([]byte(nil), sig...), trusted...))
	head := append(append([]byte("Ed"), p.ID[:]...), sig...)
	return []byte(untrustedHead + " signature from finora-sign\n" + strict.EncodeToString(head) + "\n" +
		trustedHead + trusted + "\n" + strict.EncodeToString(global) + "\n"), nil
}

// SignManifest signs a manifest whose text is already valid; the trusted comment names the product and version.
func SignManifest(p PrivateKey, manifest []byte) ([]byte, error) {
	m, err := ParseManifest(manifest)
	if err != nil {
		return nil, err
	}
	return Sign(p, manifest, "finora-update "+m.Version)
}

// VerifySignature checks both signatures of sig over manifest against the keys: the one whose id the signature names must
// verify. It returns the key that signed.
func VerifySignature(keys []Key, manifest, sig []byte) (Key, error) {
	if len(keys) == 0 {
		return Key{}, errors.New("no trusted key")
	}
	if len(sig) > maxSigBytes {
		return Key{}, errors.New("signature file too long")
	}
	s := string(sig)
	if strings.ContainsRune(s, '\r') || !strings.HasSuffix(s, "\n") {
		return Key{}, errors.New("signature file: line endings must be LF")
	}
	lines := strings.Split(strings.TrimSuffix(s, "\n"), "\n")
	if len(lines) != 4 || !strings.HasPrefix(lines[0], untrustedHead) || !strings.HasPrefix(lines[2], trustedHead) {
		return Key{}, errors.New("signature file: not four minisign lines")
	}
	head, err := strict.DecodeString(lines[1])
	if err != nil || len(head) != 2+idLen+ed25519.SignatureSize {
		return Key{}, errors.New("signature file: bad signature line")
	}
	if string(head[:2]) != "Ed" {
		return Key{}, errors.New("signature file: only the legacy Ed algorithm is accepted")
	}
	global, err := strict.DecodeString(lines[3])
	if err != nil || len(global) != ed25519.SignatureSize {
		return Key{}, errors.New("signature file: bad global signature line")
	}
	trusted := lines[2][len(trustedHead):]
	if !plainComment(trusted) {
		return Key{}, errors.New("signature file: bad trusted comment")
	}
	var id [idLen]byte
	copy(id[:], head[2:2+idLen])
	sigBytes := head[2+idLen:]
	for _, k := range keys {
		if k.ID != id {
			continue
		}
		if !ed25519.Verify(k.Pub, manifest, sigBytes) {
			return Key{}, errors.New("bad signature")
		}
		if !ed25519.Verify(k.Pub, append(append([]byte(nil), sigBytes...), trusted...), global) {
			return Key{}, errors.New("bad global signature")
		}
		return k, nil
	}
	return Key{}, fmt.Errorf("unknown key id %s", KeyIDString(id))
}

// Verify checks the signature, then reads the manifest. Nothing in the manifest is believed before the signature holds.
func Verify(keys []Key, manifest, sig []byte) (Manifest, error) {
	if _, err := VerifySignature(keys, manifest, sig); err != nil {
		return Manifest{}, err
	}
	return ParseManifest(manifest)
}
