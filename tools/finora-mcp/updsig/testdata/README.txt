TEST-ONLY. Everything in this folder is for the tests of the Go package and of the Rust crate kb-update.

TEST-ONLY.key is a signing key that is public on purpose: it proves nothing about a release. It must never be listed in
keys.txt, and the tests of both languages fail if it is. The real keys are made by the owner with `finora-sign keygen`; their
private halves are never in this repository.

manifest.txt and manifest.txt.minisig are a manifest and its signature by the test key (the Go signer reproduces the signature
byte for byte; the Rust verifier accepts it). wrong-key-same-id.minisig is the same manifest signed by another key that carries
the test key's id; unknown-id.minisig is signed by a key with another id.

`UPDSIG_REGEN=1 go test ./updsig -run Golden` rewrites the generated files.
