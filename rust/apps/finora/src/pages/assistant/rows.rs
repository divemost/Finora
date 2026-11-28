//! The messages of the conversation as the panel draws them: the minimal formatting of `Rich` in AssistantPanel.tsx and one
//! `ChatRow` per message. No Slint beyond the row type.
use crate::{ChatRow, MdBlock};
use kb_i18n::Catalog;
use kb_rules::mask::mask_numbers;
use serde_json::Value;
use slint::{ModelRc, VecModel};
use std::collections::HashSet;

/// A block of an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Block {
    Paragraph(String),
    Heading(String),
    Bullet(String),
}

/// `# ` to `###### `.
fn heading(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches('#');
    let hashes = line.len() - rest.len();
    ((1..=6).contains(&hashes) && rest.starts_with(' ')).then(|| &rest[1..])
}

/// `/^\s*[-•*] /`.
fn bullet(line: &str) -> Option<&str> {
    let rest = line.trim_start();
    let mut chars = rest.chars();
    let first = chars.next()?;
    (matches!(first, '-' | '•' | '*') && chars.as_str().starts_with(' ')).then(|| &chars.as_str()[1..])
}

/// The part inside `**bold**` or `` `code` `` at the start of `tail` and what follows it: the marks need at least one character
/// between them that is not the mark's own.
fn marked(tail: &str) -> Option<(&str, &str)> {
    let (open, stop) = if tail.starts_with("**") {
        ("**", '*')
    } else if tail.starts_with('`') {
        ("`", '`')
    } else {
        return None;
    };
    let body = &tail[open.len()..];
    let end = body.find(stop).filter(|e| *e > 0)?;
    body[end..].strip_prefix(open).map(|rest| (&body[..end], rest))
}

/// `**bold**` and `` `code` `` lose their marks (the panel draws one style per block); anything else stays.
fn plain(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(i) = rest.find(['*', '`']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if let Some((inner, after)) = marked(tail) {
            out.push_str(inner);
            rest = after;
        } else {
            out.push(tail.as_bytes()[0] as char);
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// `text.split(/\n{2,}/)`.
fn paragraphs(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let (mut out, mut start, mut i) = (Vec::new(), 0, 0);
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            let mut end = i;
            while end < bytes.len() && bytes[end] == b'\n' {
                end += 1;
            }
            if end - i >= 2 {
                out.push(&text[start..i]);
                start = end;
            }
            i = end;
        } else {
            i += 1;
        }
    }
    out.push(&text[start..]);
    out
}

/// The blocks of a text: paragraphs are split at blank lines; in a paragraph runs of bullet lines become bullets, a heading
/// line a heading and the other lines one block with line breaks.
pub(super) fn blocks(text: &str) -> Vec<Block> {
    let mut out = Vec::new();
    for paragraph in paragraphs(text) {
        let mut lines: Vec<String> = Vec::new();
        let flush = |lines: &mut Vec<String>, out: &mut Vec<Block>| {
            if !lines.is_empty() {
                out.push(Block::Paragraph(lines.join("\n")));
                lines.clear();
            }
        };
        for line in paragraph.split('\n') {
            if let Some(item) = bullet(line) {
                flush(&mut lines, &mut out);
                out.push(Block::Bullet(plain(item)));
            } else if let Some(title) = heading(line) {
                flush(&mut lines, &mut out);
                out.push(Block::Heading(plain(title)));
            } else {
                lines.push(plain(line));
            }
        }
        flush(&mut lines, &mut out);
    }
    out.retain(|b| !matches!(b, Block::Paragraph(t) if t.trim().is_empty()));
    out
}

/// What the conversation is shown with: the assistant's name and company for the texts, whether numbers are hidden and which
/// reasoning boxes are open.
pub(super) struct Look<'a> {
    pub cat: &'a Catalog,
    pub ai: &'a str,
    pub company: &'a str,
    pub hide_numbers: bool,
    pub open: &'a HashSet<String>,
}

impl Look<'_> {
    /// The messages on screen hide account numbers like the pages do.
    fn shown(&self, text: &str) -> String {
        if self.hide_numbers {
            mask_numbers(text)
        } else {
            text.to_owned()
        }
    }

    fn vars(&self) -> [(&str, &str); 2] {
        [("ai", self.ai), ("aiCompany", self.company)]
    }

    /// The tools of an answer, each name once: "Budgets · Transactions".
    fn tools(&self, tools: &[Value]) -> String {
        let mut seen: Vec<String> = Vec::new();
        for name in tools.iter().filter_map(|t| t["name"].as_str()) {
            let key = format!("assistant.tool.{name}");
            let text = self.cat.t(&key);
            let text = if text == key { name.replace('_', " ") } else { text };
            if !seen.contains(&text) {
                seen.push(text);
            }
        }
        seen.join(" · ")
    }

    /// The line of a CSV check: running, failed or done.
    fn check(&self, check: &Value, failed: bool) -> (String, bool) {
        let file = check["fileName"].as_str().unwrap_or("");
        let num = |k: &str| check[k].as_i64().unwrap_or(0).to_string();
        if check["done"] != true {
            let (done, total) = (num("groupsDone"), num("groupsTotal"));
            let text = if check["groupsTotal"].as_i64().unwrap_or(0) > 0 {
                self.cat.tv("assistant.checkRunningGroups", &[("file", file), ("done", &done), ("total", &total)])
            } else {
                self.cat.tv("assistant.checkRunning", &[("file", file)])
            };
            return (text, true);
        }
        if failed {
            return (self.cat.tv("assistant.checkFailed", &[("file", file)]), false);
        }
        let vars = [
            ("file", file),
            ("categorised", &num("categorised")),
            ("renamed", &num("renamed")),
            ("rules", &num("rules")),
            ("existing", &num("existing")),
        ];
        (self.cat.tv("assistant.checkDone", &vars), false)
    }

    /// One message of the status.
    pub(super) fn row(&self, m: &Value) -> ChatRow {
        let text = |k: &str| m[k].as_str().unwrap_or("");
        let mut row = ChatRow { kind: "assistant".into(), id: text("id").into(), ..ChatRow::default() };
        match text("role") {
            "user" => {
                row.kind = "user".into();
                row.text = self.shown(text("text")).into();
            }
            "confirm" => {
                let state = text("state");
                row.summary = self.shown(text("summary")).into();
                row.state = state.into();
                if state == "auto" {
                    row.kind = "auto".into();
                    row.failed = m["failed"] == true;
                    row.header = self.cat.t(if row.failed { "assistant.autoFailed" } else { "assistant.autoDone" }).into();
                } else {
                    row.kind = "confirm".into();
                    row.header = self.cat.tv("assistant.wantsTo", &self.vars()).into();
                    row.state_label = match state {
                        "approved" => self.cat.t("assistant.approved"),
                        "declined" => self.cat.t("assistant.declined"),
                        _ => String::new(),
                    }
                    .into();
                }
            }
            _ => {
                let answer = text("text");
                let error = text("error");
                let check = m.get("check").filter(|c| c.is_object());
                let check_line = check.map(|c| self.check(c, !error.is_empty()));
                let check_running = check.is_some_and(|c| c["done"] != true);
                row.blocks = ModelRc::new(VecModel::from(
                    blocks(&self.shown(answer))
                        .into_iter()
                        .map(|b| {
                            let (kind, text) = match b {
                                Block::Paragraph(t) => ("p", t),
                                Block::Heading(t) => ("h", t),
                                Block::Bullet(t) => ("li", t),
                            };
                            MdBlock { kind: kind.into(), text: text.into() }
                        })
                        .collect::<Vec<_>>(),
                ));
                let tools: &[Value] = m["tools"].as_array().map_or(&[], |t| t.as_slice());
                row.tools = self.tools(tools).into();
                row.error = self.shown(error).into();
                if let Some((line, live)) = check_line {
                    row.check = line.into();
                    row.check_live = live;
                }
                let thinking = text("thinking");
                row.has_thinking = !thinking.trim().is_empty();
                if row.has_thinking {
                    let live = answer.is_empty() && error.is_empty() && !check_running;
                    row.thinking_live = live;
                    row.thinking_label = self.cat.t(if live { "assistant.thinkingLive" } else { "assistant.thinkingShown" }).into();
                    row.thinking_open = self.open.contains(text("id"));
                    row.thinking = thinking.trim().into();
                }
            }
        }
        row
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(t: &str) -> Block {
        Block::Paragraph(t.into())
    }

    #[test]
    fn headings_bullets_and_paragraphs_become_blocks() {
        let text = "## Spending\nYou spent **€120** on `groceries`.\nThat is fine.\n\n- Rent\n* Food\n• Fun\n\n###No space is no heading";
        assert_eq!(
            blocks(text),
            vec![
                Block::Heading("Spending".into()),
                p("You spent €120 on groceries.\nThat is fine."),
                Block::Bullet("Rent".into()),
                Block::Bullet("Food".into()),
                Block::Bullet("Fun".into()),
                p("###No space is no heading"),
            ]
        );
    }

    #[test]
    fn marks_without_a_partner_stay_and_html_is_never_interpreted() {
        assert_eq!(blocks("2 * 3 = 6 and **open"), vec![p("2 * 3 = 6 and **open")]);
        assert_eq!(blocks("<b>bold</b> and ``x"), vec![p("<b>bold</b> and ``x")]);
        assert_eq!(blocks(""), Vec::<Block>::new());
        assert_eq!(blocks("a\n\n\n\nb"), vec![p("a"), p("b")]);
    }

    fn look<'a>(cat: &'a Catalog, open: &'a HashSet<String>, hide: bool) -> Look<'a> {
        Look { cat, ai: "Mistral", company: "Mistral AI", hide_numbers: hide, open }
    }

    #[test]
    fn rows_follow_the_kind_of_message_and_hide_numbers() {
        crate::testkit::run(|| {
            let cat = Catalog::new("en");
            let open = HashSet::from(["a1".to_owned()]);
            let l = look(&cat, &open, true);
            let user = l.row(&json!({ "id": "u", "role": "user", "text": "Pay BE68 5390 0754 7034 now" }));
            assert_eq!(user.kind, "user");
            assert!(!user.text.contains("5390 0754"), "{}", user.text);
            let shown = look(&cat, &open, false).row(&json!({ "id": "u", "role": "user", "text": "Pay BE68 5390 0754 7034 now" }));
            assert!(shown.text.contains("5390 0754"));

            let answer = l.row(&json!({
                "id": "a1", "role": "assistant", "text": "- one\n- two", "thinking": " hmm ", "error": "Stopped.",
                "tools": [{ "name": "budgets_list", "ok": true }, { "name": "budgets_list", "ok": true }, { "name": "odd_tool", "ok": false }]
            }));
            assert_eq!((answer.kind.as_str(), answer.tools.as_str()), ("assistant", "Budgets · odd tool"));
            assert_eq!((answer.has_thinking, answer.thinking_open, answer.thinking_live), (true, true, false));
            assert_eq!(answer.thinking_label, cat.t("assistant.thinkingShown"));
            assert_eq!(slint::Model::row_count(&answer.blocks), 2);
            assert_eq!(answer.error, "Stopped.");

            let live = l.row(&json!({ "id": "a2", "role": "assistant", "text": "", "thinking": "x", "tools": [] }));
            assert_eq!((live.thinking_live, live.thinking_open), (true, false));
            assert_eq!(live.thinking_label, cat.t("assistant.thinkingLive"));
        });
    }

    #[test]
    fn a_change_that_asks_waits_and_one_that_was_made_says_so() {
        crate::testkit::run(|| {
            let cat = Catalog::new("en");
            let open = HashSet::new();
            let l = look(&cat, &open, true);
            let wait =
                l.row(&json!({ "id": "c", "role": "confirm", "op": "budgets.set", "summary": "Set Food to 250", "state": "pending" }));
            assert_eq!((wait.kind.as_str(), wait.state.as_str(), wait.header.as_str()), ("confirm", "pending", "Mistral wants to"));
            assert_eq!(wait.state_label, "");
            let done = l.row(&json!({ "id": "c", "role": "confirm", "op": "x", "summary": "s", "state": "declined" }));
            assert_eq!(done.state_label, "Declined");
            let auto = l.row(&json!({ "id": "c", "role": "confirm", "op": "x", "summary": "s", "state": "auto", "failed": true }));
            assert_eq!((auto.kind.as_str(), auto.failed, auto.header.as_str()), ("auto", true, cat.t("assistant.autoFailed").as_str()));
        });
    }

    #[test]
    fn the_check_of_a_csv_file_says_where_it_is() {
        crate::testkit::run(|| {
            let cat = Catalog::new("en");
            let open = HashSet::new();
            let l = look(&cat, &open, false);
            let run = |check: Value, error: &str| {
                l.row(&json!({ "id": "k", "role": "assistant", "text": "", "tools": [], "error": error, "check": check }))
            };
            let running = run(json!({ "fileName": "a.csv", "groupsDone": 1, "groupsTotal": 4, "done": false }), "");
            assert_eq!((running.check.as_str(), running.check_live), ("Checking a.csv: 1 of 4 groups…", true));
            let start = run(json!({ "fileName": "a.csv", "groupsDone": 0, "groupsTotal": 0, "done": false }), "");
            assert_eq!(start.check, "Checking a.csv…");
            let failed = run(json!({ "fileName": "a.csv", "groupsDone": 1, "groupsTotal": 4, "done": true }), "boom");
            assert_eq!((failed.check.as_str(), failed.check_live), ("The check of a.csv didn’t finish.", false));
            let done = run(
                json!({ "fileName": "a.csv", "groupsDone": 4, "groupsTotal": 4, "done": true, "categorised": 7, "renamed": 2, "rules": 1, "existing": 0 }),
                "",
            );
            assert!(done.check.starts_with("Checked a.csv: 7 categorised, 2 renamed, 1 rules"), "{}", done.check);
        });
    }
}
