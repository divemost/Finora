package updsig

import (
	_ "embed"
)

// keysText is keys.txt: the public keys the app trusts, primary first, then the backup. Rust reads the same file.
//
//go:embed keys.txt
var keysText string

// TrustedKeys are the keys built into this program. A release has exactly two (see the tests); until the owner has put them
// into keys.txt there are none, and every check fails with "no trusted key".
func TrustedKeys() ([]Key, error) { return ParseKeys(keysText) }
