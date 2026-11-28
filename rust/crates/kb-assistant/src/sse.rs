//! Server-sent events, read the way the TypeScript reads them.
//!
//! * [`parse_line`] and [`DataLines`] are `events()` of src/main/assistant/openai.ts, the stream of the OpenAI-compatible
//!   providers: text is cut into lines at `\n`, each line is trimmed (JavaScript `trim`), only `data:` lines count, `[DONE]`
//!   ends the stream, a payload that is not JSON is skipped (a keep-alive), and anything else is ignored. There are no blank-line
//!   frames: every `data:` line is an event by itself.
//! * [`EventParser`] is the framing of the Anthropic SDK's `SSEDecoder` (`event:` and `data:` fields, a blank line ends an event),
//!   which Claude's stream needs (the chat loop, batch A2).
//!
//! Both take what the network hands over: [`DataLines`] bytes (a character may be cut between two chunks, as a `TextDecoder`
//! with `stream: true` copes with), [`parse_line`] and [`EventParser`] whole lines without their line ending (what
//! `HttpClient::stream` delivers).
use kb_core::jsstr::js_trim;
use serde_json::Value;

/// What one line of an OpenAI-style stream is.
#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    /// Not a data line, or a payload that is not JSON: skipped.
    Skip,
    /// `data: [DONE]`: the stream is over.
    Done,
    Data(Value),
}

/// One line of an OpenAI-style stream (`line` without its line ending).
pub fn parse_line(line: &str) -> Line {
    let line = js_trim(line);
    let Some(rest) = line.strip_prefix("data:") else { return Line::Skip };
    let data = js_trim(rest);
    if data == "[DONE]" {
        return Line::Done;
    }
    serde_json::from_str(data).map_or(Line::Skip, Line::Data)
}

/// Cuts a byte stream into lines and reads them as [`parse_line`] does. Keeps the unfinished line and the unfinished character.
#[derive(Debug, Default)]
pub struct DataLines {
    /// Bytes of an incomplete UTF-8 character at the end of the last chunk.
    pending: Vec<u8>,
    /// The unfinished line.
    buf: String,
    done: bool,
}

impl DataLines {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether `[DONE]` has been seen: nothing after it is read.
    pub fn is_done(&self) -> bool {
        self.done
    }

    /// Feeds a chunk; returns the events its complete lines held, up to `[DONE]`.
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<Value> {
        let mut out = Vec::new();
        if self.done {
            return out;
        }
        self.pending.extend_from_slice(chunk);
        let valid = match std::str::from_utf8(&self.pending) {
            Ok(s) => s.len(),
            // A cut character waits for the next chunk; bytes that can never be a character become U+FFFD, as TextDecoder does.
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => self.pending.len(),
        };
        let taken: Vec<u8> = self.pending.drain(..valid).collect();
        self.buf.push_str(&String::from_utf8_lossy(&taken));
        while let Some(nl) = self.buf.find('\n') {
            let line: String = self.buf.drain(..=nl).collect();
            match parse_line(&line[..line.len() - 1]) {
                Line::Skip => {}
                Line::Done => {
                    self.done = true;
                    return out;
                }
                Line::Data(v) => out.push(v),
            }
        }
        out
    }
}

/// One event of an Anthropic-style stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub event: Option<String>,
    pub data: String,
}

/// The framing of the Anthropic SDK's `SSEDecoder`: `event:` names the event, `data:` lines are joined by `\n`, a line that starts
/// with `:` is a comment, `id:` and `retry:` are read and dropped, one leading space of a value goes, and a blank line ends the
/// event (ignored when nothing came before it).
#[derive(Debug, Default)]
pub struct EventParser {
    event: Option<String>,
    data: Vec<String>,
}

impl EventParser {
    pub fn new() -> Self {
        Self::default()
    }

    /// One line without its line ending; the finished event when it was the blank line that ends one.
    pub fn line(&mut self, line: &str) -> Option<Event> {
        if line.is_empty() {
            if self.event.is_none() && self.data.is_empty() {
                return None;
            }
            return Some(Event { event: self.event.take(), data: std::mem::take(&mut self.data).join("\n") });
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event = Some(value.to_owned()),
            "data" => self.data.push(value.to_owned()),
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn lines_are_data_done_or_skipped() {
        assert_eq!(parse_line("data: {\"a\":1}"), Line::Data(json!({"a": 1})));
        assert_eq!(parse_line("  data:{\"a\":1}  \r"), Line::Data(json!({"a": 1})));
        assert_eq!(parse_line("data: [DONE]"), Line::Done);
        assert_eq!(parse_line("data:[DONE] "), Line::Done);
        assert_eq!(parse_line("data: not json"), Line::Skip);
        assert_eq!(parse_line(": keep-alive"), Line::Skip);
        assert_eq!(parse_line("event: message"), Line::Skip);
        assert_eq!(parse_line(""), Line::Skip);
        // The prefix is matched after trimming, as `line.startsWith('data:')` is.
        assert_eq!(parse_line("\u{feff}data: 1"), Line::Data(json!(1)));
    }

    #[test]
    fn chunks_are_cut_into_lines_and_characters() {
        let mut d = DataLines::new();
        assert!(d.feed(b"data: {\"t\":\"a").is_empty());
        assert_eq!(d.feed(b"b\"}\n\ndata: {\"t\":\"c\"}\r\n"), vec![json!({"t": "ab"}), json!({"t": "c"})]);
        // A two-byte character split between chunks arrives whole.
        let text = "data: {\"t\":\"é\"}\n".as_bytes();
        let cut = text.iter().position(|b| *b == 0xC3).unwrap() + 1;
        assert!(d.feed(&text[..cut]).is_empty());
        assert_eq!(d.feed(&text[cut..]), vec![json!({"t": "é"})]);
        // Nothing after [DONE] is read.
        assert_eq!(d.feed(b"data: 1\ndata: [DONE]\ndata: 2\n"), vec![json!(1)]);
        assert!(d.is_done());
        assert!(d.feed(b"data: 3\n").is_empty());
    }

    #[test]
    fn an_unfinished_last_line_is_not_an_event() {
        let mut d = DataLines::new();
        assert!(d.feed(b"data: 1").is_empty());
        assert_eq!(d.feed(b"\n"), vec![json!(1)]);
    }

    #[test]
    fn events_follow_the_sdk_framing() {
        let mut p = EventParser::new();
        let lines = ["event: message_start", "data: {\"a\":1}", "", ": comment", "data: x", "data:y", "id: 7", "", "", "event: ping", ""];
        let events: Vec<Event> = lines.iter().filter_map(|l| p.line(l)).collect();
        assert_eq!(
            events,
            vec![
                Event { event: Some("message_start".into()), data: "{\"a\":1}".into() },
                Event { event: None, data: "x\ny".into() },
                Event { event: Some("ping".into()), data: String::new() },
            ]
        );
    }
}
