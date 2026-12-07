package updsig

import (
	_ "embed"
)

// keysText is keys.txt: the public keys the app trusts, primary first, then the backup. Rust reads the same file.
//
//go:embed keys.txt
var keysText string

// TrustedKeys are the keys built into this program. A release has exactly two, the primary and the backup (the tests pin them).
// With an empty list every check fails with "no trusted key"; the tests inject one.
func TrustedKeys() ([]Key, error) { return ParseKeys(keysText) }
