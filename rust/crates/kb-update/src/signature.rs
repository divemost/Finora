//! The signed update manifest: its grammar, the minisign file format (legacy Ed25519 algorithm "Ed") and the keys the app
//! trusts. `tools/finora-mcp/updsig` (Go) implements the same format for the update helper and the `finora-sign` release tool;
//! both read the same `keys.txt` and the same fixtures in `updsig/testdata`, which keeps the two in step.
//!
//! A manifest lists the product, the version and the name, size and SHA-256 of every file of a release. It is the only
//! authority: both signatures of the signature file are checked, but nothing in the signature file's comments is read.
//!
//! ```text
//! finora-update 1
//! version 0.31.0
//! file <64 lowercase hex> <size, 1..=512 MiB> <name>
//! ```
//!
//! The signature file has four lines: `untrusted comment: ...`, base64 of `"Ed" || key id (8) || signature (64)`,
//! `trusted comment: ...` and base64 of the global signature (64), which covers the signature bytes and the trusted comment.
use crate::release::{newer, safe_asset_name};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use ring::signature::{UnparsedPublicKey, ED25519};

/// The names of the two release files that carry the manifest.
pub const MANIFEST_ASSET: &str = "finora-update.txt";
pub const SIGNATURE_ASSET: &str = "finora-update.txt.minisig";
/// The most a manifest and a signature file may be (the answer is read up to this size).
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
pub const MAX_SIGNATURE_BYTES: usize = 4 * 1024;

const MAGIC: &str = "finora-update 1";
const MAX_FILES: usize = 64;
const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
const ID_LEN: usize = 8;
const UNTRUSTED: &str = "untrusted comment:";
const TRUSTED: &str = "trusted comment: ";

/// `keys.txt` of the Go package: one minisign public key per line, the primary first, then the offline backup. The same
/// file is embedded in the update helper.
const KEYS_TXT: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tools/finora-mcp/updsig/keys.txt"));

/// Why a release's files are not trusted. The text is English, for the log; the person sees the text of the code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureError {
    /// The release has no manifest or no signature file.
    Missing,
    /// A malformed file, an unknown key id, a bad signature or a manifest that breaks the grammar.
    Invalid(String),
    /// A genuine manifest that is not about this release: another version than the tag, not newer, or the file is not listed.
    Mismatch(String),
}

fn invalid<T>(why: &str) -> Result<T, SignatureError> {
    Err(SignatureError::Invalid(why.to_owned()))
}

fn id_text(id: &[u8]) -> String {
    id.iter().rev().map(|b| format!("{b:02X}")).collect()
}

/// A public key the app trusts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    pub id: [u8; ID_LEN],
    pub public: [u8; 32],
}

impl Key {
    /// The key id as minisign prints it: the bytes reversed, upper-case hex.
    pub fn id_text(&self) -> String {
        id_text(&self.id)
    }

    /// The public key line, "RW...".
    pub fn to_line(&self) -> String {
        let mut raw = b"Ed".to_vec();
        raw.extend_from_slice(&self.id);
        raw.extend_from_slice(&self.public);
        STANDARD.encode(raw)
    }
}

/// One public key line.
pub fn parse_key(line: &str) -> Result<Key, SignatureError> {
    let raw = STANDARD.decode(line).ok().filter(|r| r.len() == 2 + ID_LEN + 32 && r.starts_with(b"Ed"));
    let Some(raw) = raw else { return invalid("not a minisign public key (legacy Ed)") };
    let (mut id, mut public) = ([0; ID_LEN], [0; 32]);
    id.copy_from_slice(&raw[2..2 + ID_LEN]);
    public.copy_from_slice(&raw[2 + ID_LEN..]);
    Ok(Key { id, public })
}

/// A list of public keys, one per line. Blank lines, lines that start with `#` and minisign's own `untrusted comment:` lines
/// are skipped.
pub fn parse_keys(text: &str) -> Result<Vec<Key>, SignatureError> {
    text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with(UNTRUSTED)).map(parse_key).collect()
}

/// The keys built into this program (`keys.txt`). A release has exactly two, the primary and the backup (the tests pin
/// them). With an empty list every check fails with "no trusted key"; the tests inject one.
pub fn built_in_keys() -> Result<Vec<Key>, SignatureError> {
    parse_keys(KEYS_TXT)
}

/// One `file` line of a manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestFile {
    pub name: String,
    pub size: u64,
    /// 64 lowercase hex digits.
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// Plain `x.y.z`.
    pub version: String,
    pub files: Vec<ManifestFile>,
}

impl Manifest {
    /// The entry with exactly this name.
    pub fn find(&self, name: &str) -> Option<&ManifestFile> {
        self.files.iter().find(|f| f.name == name)
    }
}

/// ASCII digits without a leading zero (a lone 0 is fine), at most nine of them.
fn plain_number(s: &str) -> Option<u64> {
    let ok = !s.is_empty() && s.len() <= 9 && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'));
    ok.then(|| s.parse().ok()).flatten()
}

fn plain_version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| plain_number(p).is_some())
}

fn lower_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Reads a manifest and refuses everything the grammar does not allow: ASCII only, LF line endings and a final LF, at most
/// 64 KiB, the magic line, a plain version, 1 to 64 `file` lines with a lower-case SHA-256, a size of 1 to 512 MiB and a plain
/// release-file name (unique, ignoring case), and nothing else.
pub fn parse_manifest(text: &[u8]) -> Result<Manifest, SignatureError> {
    if text.len() > MAX_MANIFEST_BYTES {
        return invalid("manifest: too long");
    }
    if text.iter().any(|&b| b >= 0x80 || b == b'\r' || b == 0) {
        return invalid("manifest: not plain ASCII with LF line endings");
    }
    let text = std::str::from_utf8(text).or_else(|_| invalid("manifest: not plain ASCII"))?;
    let Some(body) = text.strip_suffix('\n') else { return invalid("manifest: no final line feed") };
    let mut lines = body.split('\n');
    if lines.next() != Some(MAGIC) {
        return invalid("manifest: not a Finora update manifest");
    }
    let version = lines.next().and_then(|l| l.strip_prefix("version ")).filter(|v| plain_version(v));
    let Some(version) = version else { return invalid("manifest: bad version line") };
    let mut files: Vec<ManifestFile> = Vec::new();
    for line in lines {
        let fields: Vec<&str> = line.split(' ').collect();
        let [keyword, sha256, size, name] = fields[..] else { return invalid("manifest: bad line") };
        if keyword != "file" {
            return invalid("manifest: bad line");
        }
        if !lower_hex_64(sha256) {
            return invalid("manifest: bad checksum");
        }
        let Some(size) = plain_number(size).filter(|s| (1..=MAX_FILE_BYTES).contains(s)) else { return invalid("manifest: bad size") };
        if !safe_asset_name(name) {
            return invalid("manifest: unsafe file name");
        }
        if files.iter().any(|f| f.name.eq_ignore_ascii_case(name)) {
            return invalid("manifest: file listed twice");
        }
        files.push(ManifestFile { name: name.to_owned(), size, sha256: sha256.to_owned() });
    }
    if files.is_empty() || files.len() > MAX_FILES {
        return invalid("manifest: needs 1 to 64 files");
    }
    Ok(Manifest { version: version.to_owned(), files })
}

fn plain_comment(s: &str) -> bool {
    s.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

fn decode(line: &str, len: usize) -> Option<Vec<u8>> {
    STANDARD.decode(line).ok().filter(|r| r.len() == len)
}

/// Checks both signatures of `sig` over `manifest`: the key whose id the signature names must verify them. Returns that key.
pub fn verify_signature<'k>(keys: &'k [Key], manifest: &[u8], sig: &[u8]) -> Result<&'k Key, SignatureError> {
    if keys.is_empty() {
        return invalid("no trusted key");
    }
    if sig.len() > MAX_SIGNATURE_BYTES {
        return invalid("signature file too long");
    }
    let sig = std::str::from_utf8(sig).or_else(|_| invalid("signature file: not text"))?;
    let Some(body) = sig.strip_suffix('\n').filter(|_| !sig.contains('\r')) else {
        return invalid("signature file: line endings must be LF");
    };
    let lines: Vec<&str> = body.split('\n').collect();
    let [first, second, third, fourth] = lines[..] else { return invalid("signature file: not four minisign lines") };
    let Some(trusted) = third.strip_prefix(TRUSTED).filter(|_| first.starts_with(UNTRUSTED)) else {
        return invalid("signature file: not four minisign lines");
    };
    let Some(head) = decode(second, 2 + ID_LEN + 64) else { return invalid("signature file: bad signature line") };
    if &head[..2] != b"Ed" {
        return invalid("signature file: only the legacy Ed algorithm is accepted");
    }
    let Some(global) = decode(fourth, 64) else { return invalid("signature file: bad global signature line") };
    if !plain_comment(trusted) {
        return invalid("signature file: bad trusted comment");
    }
    let (id, signature) = (&head[2..2 + ID_LEN], &head[2 + ID_LEN..]);
    let Some(key) = keys.iter().find(|k| k.id == id) else {
        return Err(SignatureError::Invalid(format!("unknown key id {}", id_text(id))));
    };
    let public = UnparsedPublicKey::new(&ED25519, key.public);
    if public.verify(manifest, signature).is_err() {
        return invalid("bad signature");
    }
    let covered = [signature, trusted.as_bytes()].concat();
    if public.verify(&covered, &global).is_err() {
        return invalid("bad global signature");
    }
    Ok(key)
}

/// Checks the signature, then reads the manifest. Nothing in the manifest is believed before the signature holds.
pub fn verify(keys: &[Key], manifest: &[u8], sig: &[u8]) -> Result<Manifest, SignatureError> {
    verify_signature(keys, manifest, sig)?;
    parse_manifest(manifest)
}

/// What ties a verified manifest to the release being offered: the manifest's version is the release tag without its `v`
/// (so a fake tag cannot carry a genuine older manifest) and it is newer than the running version.
pub fn bind_release(manifest: &Manifest, tag_version: &str, current: &str) -> Result<(), SignatureError> {
    let mismatch = |why: &str| Err(SignatureError::Mismatch(why.to_owned()));
    if manifest.version != tag_version {
        return mismatch("the manifest is for another version than the release tag");
    }
    if !newer(&manifest.version, current) {
        return mismatch("the manifest's version is not newer than the running one");
    }
    Ok(())
}

/// `bind_release`, and `name` must be listed. Returns the file's entry: its hash and size are the only ones the app believes.
pub fn bind<'m>(manifest: &'m Manifest, tag_version: &str, current: &str, name: &str) -> Result<&'m ManifestFile, SignatureError> {
    bind_release(manifest, tag_version, current)?;
    manifest.find(name).ok_or_else(|| SignatureError::Mismatch("the manifest does not list the update file".to_owned()))
}

/// Signing, for tests and the release tool's cross-checks only (feature `signing`; the app never signs).
#[cfg(feature = "signing")]
pub mod signing {
    use super::{Key, ID_LEN, STANDARD, TRUSTED, UNTRUSTED};
    use base64::Engine;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    /// The TEST-ONLY private key line (`updsig/testdata/TEST-ONLY.key`): public on purpose, it must never be in `keys.txt`.
    pub const TEST_ONLY_KEY: &str =
        include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tools/finora-mcp/updsig/testdata/TEST-ONLY.key"));

    /// A private key: its id and the Ed25519 seed.
    pub struct PrivateKey {
        pub id: [u8; ID_LEN],
        pub seed: [u8; 32],
    }

    impl PrivateKey {
        /// The line of a private key file: base64 of `id || seed`.
        pub fn parse(line: &str) -> Option<Self> {
            let raw = STANDARD.decode(line.trim()).ok().filter(|r| r.len() == ID_LEN + 32)?;
            Some(Self { id: raw[..ID_LEN].try_into().ok()?, seed: raw[ID_LEN..].try_into().ok()? })
        }

        pub fn test_only() -> Self {
            Self::parse(TEST_ONLY_KEY).expect("the TEST-ONLY key file is valid")
        }

        fn pair(&self) -> Ed25519KeyPair {
            Ed25519KeyPair::from_seed_unchecked(&self.seed).expect("a 32-byte seed")
        }

        pub fn public(&self) -> Key {
            Key { id: self.id, public: self.pair().public_key().as_ref().try_into().expect("32 bytes") }
        }

        /// The signature file for `manifest`, like `finora-sign sign`: the same bytes the Go signer makes.
        pub fn sign(&self, manifest: &[u8], trusted: &str) -> Vec<u8> {
            let pair = self.pair();
            let sig = pair.sign(manifest);
            let global = pair.sign(&[sig.as_ref(), trusted.as_bytes()].concat());
            let head = [b"Ed".as_slice(), &self.id, sig.as_ref()].concat();
            format!(
                "{UNTRUSTED} signature from finora-sign\n{}\n{TRUSTED}{trusted}\n{}\n",
                STANDARD.encode(head),
                STANDARD.encode(global.as_ref())
            )
            .into_bytes()
        }

        /// `sign` with the trusted comment `finora-sign` writes: `finora-update <version>` (the manifest must be valid).
        pub fn sign_manifest(&self, manifest: &[u8]) -> Option<Vec<u8>> {
            let version = super::parse_manifest(manifest).ok()?.version;
            Some(self.sign(manifest, &format!("finora-update {version}")))
        }
    }
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "signing")]
    use super::signing::PrivateKey;
    use super::*;
    use sha2::{Digest, Sha256};

    const MANIFEST: &[u8] = include_bytes!("../../../../tools/finora-mcp/updsig/testdata/manifest.txt");
    const SIGNATURE: &str = include_str!("../../../../tools/finora-mcp/updsig/testdata/manifest.txt.minisig");
    const WRONG_KEY: &str = include_str!("../../../../tools/finora-mcp/updsig/testdata/wrong-key-same-id.minisig");
    const UNKNOWN_ID: &str = include_str!("../../../../tools/finora-mcp/updsig/testdata/unknown-id.minisig");
    const TEST_PUB: &str = include_str!("../../../../tools/finora-mcp/updsig/testdata/TEST-ONLY.pub");

    fn keys() -> Vec<Key> {
        parse_keys(TEST_PUB).unwrap()
    }

    fn invalid_with(result: Result<Manifest, SignatureError>, part: &str) {
        match result {
            Err(SignatureError::Invalid(why)) => assert!(why.contains(part), "{why:?} does not say {part:?}"),
            other => panic!("expected Invalid({part}), got {other:?}"),
        }
    }

    #[test]
    fn the_golden_signature_verifies() {
        let m = verify(&keys(), MANIFEST, SIGNATURE.as_bytes()).unwrap();
        assert_eq!((m.version.as_str(), m.files.len()), ("0.31.0", 2));
        assert_eq!(m.files[0].size, 1_048_576);
        assert_eq!(m.find("Finora-0.31.0-x86_64.AppImage").map(|f| f.size), Some(2_097_152));
        assert_eq!(m.find("finora-0.31.0-x86_64.appimage"), None, "names are compared whole");
    }

    /// Ed25519 is deterministic: signing the golden manifest with the test seed gives the Go signer's bytes.
    #[cfg(feature = "signing")]
    #[test]
    fn the_rust_signer_reproduces_the_golden_signature() {
        let test = PrivateKey::test_only();
        assert_eq!(test.public(), keys()[0]);
        assert_eq!(test.public().to_line(), TEST_PUB.lines().nth(1).unwrap());
        assert_eq!(test.sign_manifest(MANIFEST).unwrap(), SIGNATURE.as_bytes(), "the Go signer's bytes");
    }

    #[test]
    fn signatures_that_must_be_refused() {
        let good: Vec<&str> = SIGNATURE.trim_end_matches('\n').split('\n').collect();
        let join = |l: [&str; 4]| format!("{}\n", l.join("\n"));
        let rebase = |line: &str, edit: &dyn Fn(&mut Vec<u8>)| {
            let mut raw = STANDARD.decode(line).unwrap();
            edit(&mut raw);
            STANDARD.encode(raw)
        };
        let mut changed = MANIFEST.to_vec();
        changed[20] = b'9';
        let cases: Vec<(&str, Vec<u8>, String, &str)> = vec![
            ("a changed manifest byte", changed, SIGNATURE.to_owned(), "bad signature"),
            (
                "a changed trusted comment",
                MANIFEST.to_vec(),
                join([good[0], good[1], &format!("{}x", good[2]), good[3]]),
                "bad global signature",
            ),
            ("the wrong key with the id", MANIFEST.to_vec(), WRONG_KEY.to_owned(), "bad signature"),
            ("an unknown key id", MANIFEST.to_vec(), UNKNOWN_ID.to_owned(), "unknown key id"),
            ("three lines", MANIFEST.to_vec(), format!("{}\n{}\n{}\n", good[0], good[1], good[2]), "four minisign lines"),
            ("five lines", MANIFEST.to_vec(), format!("{SIGNATURE}{}\n", good[3]), "four minisign lines"),
            ("an empty file", MANIFEST.to_vec(), String::new(), "line endings"),
            ("carriage returns", MANIFEST.to_vec(), SIGNATURE.replace('\n', "\r\n"), "line endings"),
            ("no final line feed", MANIFEST.to_vec(), SIGNATURE.trim_end().to_owned(), "line endings"),
            ("bad base64", MANIFEST.to_vec(), join([good[0], &format!("!{}", &good[1][1..]), good[2], good[3]]), "bad signature line"),
            ("a short signature line", MANIFEST.to_vec(), join([good[0], &good[1][..40], good[2], good[3]]), "bad signature line"),
            ("a bad global line", MANIFEST.to_vec(), join([good[0], good[1], good[2], &good[3][..40]]), "bad global signature line"),
            (
                "the prehashed algorithm",
                MANIFEST.to_vec(),
                join([good[0], &rebase(good[1], &|b| b[1] = b'D'), good[2], good[3]]),
                "legacy Ed",
            ),
            ("no untrusted comment", MANIFEST.to_vec(), join(["x", good[1], good[2], good[3]]), "four minisign lines"),
            ("no trusted comment", MANIFEST.to_vec(), join([good[0], good[1], "x", good[3]]), "four minisign lines"),
            (
                "a control character",
                MANIFEST.to_vec(),
                join([good[0], good[1], &format!("{}\u{1}", good[2]), good[3]]),
                "bad trusted comment",
            ),
            (
                "a signature of zeroes",
                MANIFEST.to_vec(),
                join([good[0], &rebase(good[1], &|b| b[10..].fill(0)), good[2], good[3]]),
                "bad signature",
            ),
            ("a signature that is too long", MANIFEST.to_vec(), format!("{SIGNATURE}{}", "a".repeat(MAX_SIGNATURE_BYTES)), "too long"),
        ];
        for (name, manifest, sig, part) in cases {
            let result = verify(&keys(), &manifest, sig.as_bytes());
            assert!(matches!(&result, Err(SignatureError::Invalid(why)) if why.contains(part)), "{name}: {result:?}");
        }
        // The untrusted comment is not signed.
        let edited = join([&format!("{}x", good[0]), good[1], good[2], good[3]]);
        assert!(verify(&keys(), MANIFEST, edited.as_bytes()).is_ok());
        invalid_with(verify(&[], MANIFEST, SIGNATURE.as_bytes()), "no trusted key");
    }

    #[cfg(feature = "signing")]
    #[test]
    fn a_good_signature_over_a_bad_manifest_is_refused() {
        let test = PrivateKey::test_only();
        let bad = b"finora-update 1\nversion 1.0\n";
        invalid_with(verify(&keys(), bad, &test.sign(bad, "x")), "version");
        assert!(test.sign_manifest(bad).is_none());
    }

    #[test]
    fn the_manifest_grammar() {
        let h = "a".repeat(64);
        let head = "finora-update 1\nversion 1.2.3\n";
        let file = format!("file {h} 10 a.msi\n");
        let m = parse_manifest(format!("{head}{file}").as_bytes()).unwrap();
        assert_eq!(m.files, [ManifestFile { name: "a.msi".into(), size: 10, sha256: h.clone() }]);
        let many: String = (0..64).map(|i| format!("file {h} 10 f{}.msi\n", "x".repeat(i))).collect();
        assert!(parse_manifest(format!("{head}{many}").as_bytes()).is_ok(), "64 files");
        assert!(parse_manifest(format!("{head}file {h} 536870912 a.msi\n").as_bytes()).is_ok(), "512 MiB");
        let up = "A".repeat(64);
        let bad: Vec<(&str, String)> = vec![
            ("empty", String::new()),
            ("another product", format!("other-update 1\nversion 1.2.3\n{file}")),
            ("another format", format!("finora-update 2\nversion 1.2.3\n{file}")),
            ("no files", head.to_owned()),
            ("65 files", format!("{head}{many}file {h} 10 last.msi\n")),
            ("no final LF", format!("{head}{file}").trim_end().to_owned()),
            ("CR LF", format!("{head}{file}").replace('\n', "\r\n")),
            ("blank line", format!("{head}\n{file}")),
            ("trailing blank line", format!("{head}{file}\n")),
            ("unknown line", format!("{head}{file}note x\n")),
            ("version first", format!("version 1.2.3\nfinora-update 1\n{file}")),
            ("version two parts", format!("finora-update 1\nversion 1.2\n{file}")),
            ("version four parts", format!("finora-update 1\nversion 1.2.3.4\n{file}")),
            ("version suffix", format!("finora-update 1\nversion 1.2.3-beta\n{file}")),
            ("version v", format!("finora-update 1\nversion v1.2.3\n{file}")),
            ("version leading 0", format!("finora-update 1\nversion 1.02.3\n{file}")),
            ("version empty part", format!("finora-update 1\nversion 1..3\n{file}")),
            ("version spaces", format!("finora-update 1\nversion  1.2.3\n{file}")),
            ("upper case hash", format!("{head}file {up} 10 a.msi\n")),
            ("short hash", format!("{head}file {} 10 a.msi\n", &h[..63])),
            ("non hex hash", format!("{head}file {}g 10 a.msi\n", &h[..63])),
            ("size zero", format!("{head}file {h} 0 a.msi\n")),
            ("size leading zero", format!("{head}file {h} 010 a.msi\n")),
            ("size sign", format!("{head}file {h} +10 a.msi\n")),
            ("size over 512 MiB", format!("{head}file {h} 536870913 a.msi\n")),
            ("size huge", format!("{head}file {h} 99999999999999999999 a.msi\n")),
            ("size not a number", format!("{head}file {h} 1e3 a.msi\n")),
            ("two spaces", format!("{head}file {h}  10 a.msi\n")),
            ("tab", format!("{head}file\t{h} 10 a.msi\n")),
            ("no name", format!("{head}file {h} 10\n")),
            ("name with a space", format!("{head}file {h} 10 a b.msi\n")),
            ("name with a slash", format!("{head}file {h} 10 a/b.msi\n")),
            ("name dot dot", format!("{head}file {h} 10 ..\n")),
            ("name not ASCII", format!("{head}file {h} 10 \u{e9}.msi\n")),
            ("same name", format!("{head}{file}{file}")),
            ("same name, case", format!("{head}{file}file {h} 10 A.MSI\n")),
            ("a NUL", format!("{head}{file}\0\n")),
            ("too long", format!("{head}{file}#{}\n", "a".repeat(MAX_MANIFEST_BYTES))),
        ];
        for (name, text) in bad {
            assert!(parse_manifest(text.as_bytes()).is_err(), "{name}: accepted");
        }
        assert!(parse_manifest("finora-update 1\nversion 1.2.3\nfile \u{e9}".as_bytes()).is_err());
    }

    #[test]
    fn keys_round_trip_and_bad_ones_are_refused() {
        let key = &keys()[0];
        assert_eq!(parse_key(&key.to_line()).unwrap(), *key);
        assert_eq!(key.id_text(), "C65658E81066063A", "as minisign prints the id (the Go package says the same)");
        let line = key.to_line();
        for bad in ["", "RW", &line[..50], &format!("RQ{}", &line[2..]), &format!("{line}A"), &format!("!{}", &line[1..])] {
            assert!(parse_key(bad).is_err(), "{bad:?}");
        }
        assert!(parse_keys(&format!("# note\n\nuntrusted comment: x\n{line}\nnot a key\n")).is_err());
        assert_eq!(parse_keys(&format!("# note\n\nuntrusted comment: x\n{line}\n")).unwrap().len(), 1);
    }

    /// The production keys, pinned: an accidental edit of `keys.txt` fails here. Changing them is a key rotation
    /// (docs/release-signing.md).
    const PRIMARY_KEY: &str = "RWQZbNhzahcUtHb50NmguZ/C3ZRGdJyNrQORALiWrxjXsuqDI1BA59B3";
    const BACKUP_KEY: &str = "RWRHwz6NbJGJaNKa9alCsXw+uQ/WnXQQ2NW7Dd9osp0J8U/0j50LDoEw";
    /// Their key ids as `finora-sign keygen` prints them (minisign order).
    const PRIMARY_ID: &str = "B414176A73D86C19";
    const BACKUP_ID: &str = "6889916C8D3EC347";

    /// The keys of `keys.txt` are what a release is signed with: exactly the primary and the backup, in this order, never the
    /// test key.
    #[test]
    fn the_built_in_keys_are_two_and_not_the_test_key() {
        let built_in = built_in_keys().unwrap();
        let test = &keys()[0];
        assert!(built_in.iter().all(|k| k.id != test.id && k.public != test.public), "the TEST-ONLY key is in keys.txt");
        let [a, b] = &built_in[..] else { panic!("keys.txt must hold exactly the primary and the backup key, found {}", built_in.len()) };
        assert_ne!(a.id, b.id, "the two keys have the same id");
        let id = |k: &Key| k.id.iter().rev().map(|b| format!("{b:02X}")).collect::<String>();
        assert_eq!((id(a), id(b)), (PRIMARY_ID.to_string(), BACKUP_ID.to_string()), "the key ids changed");
        let lines: Vec<&str> = KEYS_TXT.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
        assert_eq!(lines, [PRIMARY_KEY, BACKUP_KEY], "keys.txt changed");
    }

    /// A distribution build (FINORA_DIST set) must not be made without the two keys: every update check would fail.
    #[test]
    fn a_distribution_build_needs_both_keys() {
        if std::env::var_os("FINORA_DIST").is_none_or(|v| v.is_empty()) {
            return;
        }
        assert_eq!(built_in_keys().unwrap().len(), 2, "keys.txt must hold exactly 2 valid keys for a distribution build");
    }

    #[test]
    fn a_manifest_is_bound_to_the_release_it_came_with() {
        let h = Sha256::digest(b"x").iter().map(|b| format!("{b:02x}")).collect::<String>();
        let m = parse_manifest(format!("finora-update 1\nversion 0.31.0\nfile {h} 10 a.msi\n").as_bytes()).unwrap();
        assert_eq!(bind(&m, "0.31.0", "0.30.0", "a.msi").unwrap().sha256, h);
        let mismatch = |r: Result<&ManifestFile, SignatureError>| matches!(r, Err(SignatureError::Mismatch(_)));
        // A fake tag that carries a genuine older manifest.
        assert!(mismatch(bind(&m, "9.9.9", "0.30.0", "a.msi")));
        // The latest genuine release replayed under its own tag is not an update.
        assert!(mismatch(bind(&m, "0.31.0", "0.31.0", "a.msi")));
        assert!(mismatch(bind(&m, "0.31.0", "0.32.0", "a.msi")));
        // Files of another release, or another name.
        assert!(mismatch(bind(&m, "0.31.0", "0.30.0", "b.msi")));
        assert!(mismatch(bind(&m, "0.31.0", "0.30.0", "A.msi")));
    }
}
