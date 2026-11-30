//! Takes anything personal out of a text before it goes into the log or a report. This is a safety net, not the main
//! protection: the log only ever receives error codes, operation names and error messages. The rules are those of
//! `src/shared/redact.ts` of the Electron app; `src/shared/redaction-cases.json` (run by the tests here and there) keeps
//! them the same.
//!
//! The `regex` crate has no look-around. Look-ahead is written as a consumed "tail" (group `t`, which the match does not
//! include) and look-behind as a check of the character before a match ([`Branch::bad_prev`]); [`replace_scan`] tries
//! the branches of an alternation in the order and at the starts a backtracking engine would. Classes are written out
//! (`[0-9]`, `[A-Za-z0-9_]`, `(?-u:\b)`) because the rules of the TypeScript are ASCII-only.
use regex::{Captures, Regex, RegexBuilder};
use std::sync::OnceLock;

/// The most text that is looked at (UTF-16 units, like the TypeScript): a longer text is cut first so a huge stack can't
/// slow the log down.
const LOOK_AT: usize = 64 * 1024;

/// What `\s` is in JavaScript (not what it is in Rust: U+FEFF is in, U+0085 is out), as the inside of a character class.
const SPACE: &str = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

/// A file name part: no slash, no space, none of the characters Windows forbids.
fn word() -> String {
    format!(r#"[^\\/{SPACE}:*?"<>|;,()]"#)
}

fn build(pattern: &str) -> Regex {
    RegexBuilder::new(pattern).size_limit(64 << 20).build().expect("redaction pattern is valid")
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// One alternative of a rule. `bad_prev`: the match may not start right after such a character (a look-behind).
struct Branch {
    re: Regex,
    bad_prev: Option<fn(char) -> bool>,
}

impl Branch {
    fn new(pattern: &str) -> Self {
        Self { re: build(pattern), bad_prev: None }
    }

    fn after(pattern: &str, bad_prev: fn(char) -> bool) -> Self {
        Self { re: build(pattern), bad_prev: Some(bad_prev) }
    }

    /// The first match from `from` on whose start passes the look-behind.
    fn next<'h>(&self, text: &'h str, from: usize) -> Option<Captures<'h>> {
        let mut at = from;
        loop {
            let caps = self.re.captures_at(text, at)?;
            let start = caps.get(0)?.start();
            let ok = self.bad_prev.is_none_or(|bad| text[..start].chars().next_back().is_none_or(|c| !bad(c)));
            if ok {
                return Some(caps);
            }
            at = start + text[start..].chars().next()?.len_utf8();
        }
    }
}

/// Where a match ends: before its tail (group `t`, a look-ahead that was consumed).
fn match_end(caps: &Captures) -> usize {
    caps.name("t").map_or_else(|| caps.get(0).map_or(0, |m| m.end()), |t| t.start())
}

/// Replaces the matches of `branches` (the leftmost start first, the earlier branch at the same start) with what `replacement` gives.
fn replace_scan(text: &str, branches: &[Branch], replacement: impl Fn(&Captures) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    let mut cache: Vec<Option<Option<Captures>>> = branches.iter().map(|_| None).collect();
    loop {
        let mut best: Option<(usize, usize)> = None;
        for (i, branch) in branches.iter().enumerate() {
            let stale = match &cache[i] {
                None => true,
                Some(Some(c)) => c.get(0).is_some_and(|m| m.start() < pos),
                Some(None) => false,
            };
            if stale {
                cache[i] = Some(branch.next(text, pos));
            }
            if let Some(Some(c)) = &cache[i] {
                let start = c.get(0).map_or(0, |m| m.start());
                if best.is_none_or(|(_, s)| start < s) {
                    best = Some((i, start));
                }
            }
        }
        let Some((i, start)) = best else { break };
        let Some(Some(caps)) = cache[i].take() else { break };
        let end = match_end(&caps);
        out.push_str(&text[pos..start]);
        out.push_str(&replacement(&caps));
        pos = end;
    }
    out.push_str(&text[pos..]);
    out
}

fn only(re: &Regex, text: &str, replacement: &str) -> String {
    re.replace_all(text, replacement).into_owned()
}

struct Rules {
    quoted: Vec<Branch>,
    unclosed: Vec<Branch>,
    url: Regex,
    home: Regex,
    path: Vec<Branch>,
    file: Regex,
    email: Regex,
    password: Vec<Branch>,
    sk: Regex,
    bearer: Regex,
    recovery: Regex,
    base32: Regex,
    hex: Regex,
    base64: Regex,
    iban: Vec<Branch>,
    number: Regex,
    amount: Vec<Branch>,
    digits: Regex,
    groups: Vec<Branch>,
}

fn rules() -> &'static Rules {
    static CELL: OnceLock<Rules> = OnceLock::new();
    CELL.get_or_init(|| {
        let word_end = "(?:$|(?P<t>[^A-Za-z0-9_]))";
        let currency = "(?i-u:EUR|USD|GBP|euros?)";
        let sign = "[€$£¥]";
        let home_children = r"(?:AppData|Documents|Desktop|Downloads|OneDrive[^\\/]*|Library|Pictures|Music|Videos|\.config|\.local|\.cache)";
        let word = word();
        let start = format!(
            r"(?:[A-Za-z]:[\\/]|\\\\{word}+[\\/]|~[\\/]|[\\/](?:media|run|Volumes|var|mnt|opt|tmp|usr|etc|home|Users|app|srv)[\\/])"
        );
        let name = format!("{word}+(?: {word}+){{0,3}}");
        let path = format!(
            r#"{start}(?:{name}[\\/])*(?:(?:{word}+ ){{0,3}}{word}*(\.[A-Za-z0-9]{{1,8}})(?:$|(?P<t>[{SPACE}:,;)\]'"]))|{word}+)"#
        );
        // Four letters or digits with at least one digit (the look-ahead of the IBAN groups).
        let group = "(?:[0-9][A-Za-z0-9]{3}|[A-Za-z][0-9][A-Za-z0-9]{2}|[A-Za-z]{2}[0-9][A-Za-z0-9]|[A-Za-z]{3}[0-9])";
        // One to three letters or digits with at least one digit (the short last group of an IBAN).
        let short = "(?:[0-9][A-Za-z0-9]{2}|[A-Za-z][0-9][A-Za-z0-9]|[A-Za-z]{2}[0-9]|[0-9][A-Za-z0-9]|[A-Za-z][0-9]|[0-9])";
        let iban = format!(
            "(?-u:\\b)[A-Za-z]{{2}}[ .-]?[0-9]{{2}}[ .-]?[A-Za-z0-9]{{4}}(?:[ .-]?{group}){{1,6}}(?:[ .-]?{short})?(?:$|(?P<t>[^A-Za-z0-9]))"
        );
        Rules {
            quoted: vec![
                Branch::new(r#""[^"\n]*""#),
                Branch::new("“[^”\n]*”"),
                Branch::new("`[^`\n]*`"),
                // `(?<!\w)` in front of a character that is not a word character is `\B`: no scan is started where it fails.
                Branch::new(&format!("(?-u:\\B)'(?:[^'\\n]|'[A-Za-z0-9_])*'{word_end}")),
            ],
            unclosed: vec![Branch::new("(?-u:\\B)['\"“`][^\\n]*")],
            url: build(&format!(r"(?-u:\b)((?i-u:[a-z][a-z0-9+.-]*))://[^{SPACE}]+")),
            home: build(&format!(
                r"(?i)(?:[A-Za-z]:|[\\/]var)?[\\/](?:Users|home)[\\/](?:[^\\/\n]+?(?P<c>[\\/]{home_children})|[^\\/{SPACE}]+)"
            )),
            path: vec![Branch::new(&path)],
            file: build(r"(?-u:\b)[A-Za-z0-9_-]+(?:[._-][A-Za-z0-9_-]+)*(\.(?i-u:csv|xlsx?|pdf|json|kasboek|ofx|qif|xml|txt|mt940|sta|camt|db|log|zip|bak))(?-u:\b)"),
            email: build(r"[A-Za-z0-9_.+-]+@[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+)+"),
            sk: build(r"(?-u:\b)sk-[A-Za-z0-9_-]{8,}"),
            bearer: build(&format!(r"(?-u:\b)(?i-u:Bearer)[{SPACE}]+[^{SPACE}]+")),
            recovery: build(r"(?-u:\b)(?i-u:[A-Z2-7]{4}(?:-[A-Z2-7]{4}){3,})(?-u:\b)"),
            base32: build(r"(?-u:\b)[A-Z2-7]{16,}(?-u:\b)"),
            hex: build(r"(?-u:\b)(?i-u:[0-9a-f]{20,})(?-u:\b)"),
            base64: build(r"[A-Za-z0-9+/]{20,}={0,2}"),
            iban: vec![Branch::new(&iban)],
            // `(?<!\p{L})` as a character in front (nothing can follow a match of this rule that another one needs).
            password: vec![Branch::new(&format!(
                r"(?i)(?:\A|(?P<p>[^\p{{L}}]))(password|wachtwoord|passwort|mot de passe|contraseña|senha|pin)([{SPACE}]*[:=][{SPACE}]*|[{SPACE}]+is[{SPACE}]+)[^{SPACE}]+"
            ))],
            number: build(r"[0-9](?:[ -]?[0-9]){12,}"),
            amount: vec![
                Branch::new(&format!(r"(?:{sign}|(?-u:\b){currency})[{SPACE}]?[0-9]+(?:[.,][0-9]+)*")),
                Branch::new(&format!(r"[0-9]+(?:[.,][0-9]+)*[{SPACE}]?(?:{sign}|{currency}(?:$|(?P<t>[^A-Za-z])))")),
                Branch::after(r"[0-9]{1,3}(?:[.,][0-9]{3})+(?:[.,][0-9]{1,2})?(?:$|(?P<t>[^0-9]))", |c| c.is_ascii_digit() || c == '.' || c == ','),
                Branch::after(r"[0-9]+[.,][0-9]{2}(?:$|(?P<t>[^0-9.,]|[.,](?:$|[^0-9])))", |c| c.is_ascii_digit() || c == '.'),
            ],
            digits: build(r"[0-9]{4,}"),
            groups: vec![Branch::after(r"[0-9]{1,4}(?:[ .][0-9]{1,4})+(?:$|(?P<t>[^0-9]))", |c| c.is_ascii_digit() || c == '.' || c == ',')],
        }
    })
}

/// The first `max` UTF-16 units of `text`, cut on a character.
fn cut(text: &str, max: usize) -> &str {
    let mut units = 0;
    for (i, c) in text.char_indices() {
        units += c.len_utf16();
        if units > max {
            return &text[..i];
        }
    }
    text
}

/// `encodeURI` of JavaScript.
fn encode_uri(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || ";,/?:@&=+$-_.!~*'()#".contains(c) {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Removes personal data from texts. Knows the home folder(s) of this computer when given (see [`Redactor::new`]).
pub struct Redactor {
    home: Option<Regex>,
    name: Option<Vec<Branch>>,
}

impl Redactor {
    /// `homes` are the home folders and user name of this computer as they may be written in messages: they are removed
    /// whatever they look like (spaces, other slashes, %20, file:///). Without them only the pattern rules apply.
    pub fn new<S: AsRef<str>>(homes: &[S]) -> Self {
        let mut variants: Vec<String> = vec![];
        let mut names: Vec<String> = vec![];
        let add = |list: &mut Vec<String>, v: String| {
            if !list.contains(&v) {
                list.push(v);
            }
        };
        for home in homes {
            let clean = home.as_ref().trim_end_matches(['\\', '/']);
            if units(clean) < 4 {
                continue;
            }
            let forward = clean.replace('\\', "/");
            for v in [clean.to_owned(), forward.clone(), forward.replace('/', "\\")] {
                add(&mut variants, v.clone());
                add(&mut variants, v.replace(' ', "%20"));
                add(&mut variants, encode_uri(&v));
            }
            let name = forward.rsplit('/').next().unwrap_or("");
            if units(name) >= 3 {
                add(&mut names, name.to_owned());
            }
        }
        let list = |mut set: Vec<String>| {
            set.sort_by_key(|v| std::cmp::Reverse(units(v)));
            set.iter().map(|v| regex::escape(v)).collect::<Vec<_>>().join("|")
        };
        let home = (!variants.is_empty()).then(|| build(&format!("(?i){}", list(variants))));
        let name = (!names.is_empty()).then(|| vec![Branch::after(&format!("(?i)(?:{})(?:$|(?P<t>[^A-Za-z0-9_]))", list(names)), is_word)]);
        Self { home, name }
    }

    /// `text` without personal data, cut to `max` UTF-16 units (300 for a message, 2048 for a stack).
    pub fn redact(&self, text: &str, max: usize) -> String {
        let r = rules();
        let mut out = cut(text, LOOK_AT).to_owned();
        if let Some(home) = &self.home {
            out = only(home, &out, "~");
        }
        if let Some(name) = &self.name {
            out = replace_scan(&out, name, |_| "[user]".into());
        }
        out = replace_scan(&out, &r.quoted, |_| "[text]".into());
        out = replace_scan(&out, &r.unclosed, |_| "[text]".into());
        out = r.url.replace_all(&out, "$1://[host]").into_owned();
        out = r.home.replace_all(&out, |c: &Captures| format!("~{}", c.name("c").map_or("", |m| m.as_str()))).into_owned();
        out = replace_scan(&out, &r.path, |c| format!("[file]{}", c.get(1).map_or("", |m| m.as_str())));
        out = r.file.replace_all(&out, "[file]$1").into_owned();
        out = only(&r.email, &out, "[email]");
        // The word after "password:", "wachtwoord is", "pin =" and the like.
        out = replace_scan(&out, &r.password, |c| format!("{}{}{}[secret]", c.name("p").map_or("", |p| p.as_str()), &c[2], &c[3]));
        for (re, to) in [(&r.sk, "[secret]"), (&r.bearer, "[secret]"), (&r.recovery, "[secret]")] {
            out = only(re, &out, to);
        }
        for re in [&r.base32, &r.hex] {
            out = only(re, &out, "[secret]");
        }
        // A long run of letters and digits (not only letters) is a key or a hash.
        out = r
            .base64
            .replace_all(&out, |c: &Captures| {
                let m = &c[0];
                if m.bytes().any(|b| b.is_ascii_digit()) {
                    "[secret]".to_owned()
                } else {
                    m.to_owned()
                }
            })
            .into_owned();
        out = replace_scan(&out, &r.iban, |_| "[iban]".into());
        out = only(&r.number, &out, "[number]");
        out = replace_scan(&out, &r.amount, |_| "[n]".into());
        out = only(&r.digits, &out, "[n]");
        // A number written in groups ("123 456", "12.34.56.789") is a number when it has 6 or more digits.
        out = replace_scan(&out, &r.groups, |c| {
            let end = match_end(c) - c.get(0).map_or(0, |m| m.start());
            let m = &c[0][..end];
            if m.bytes().filter(u8::is_ascii_digit).count() >= 6 {
                "[number]".to_owned()
            } else {
                m.to_owned()
            }
        });
        cut(&out, max).to_owned()
    }
}

#[cfg(test)]
mod tests;
