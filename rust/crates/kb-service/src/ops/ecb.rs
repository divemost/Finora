//! Service operations: fx.updateEcb (src/main/fx/ecb.ts, `parseEcbCsv` and `storeEcbRates` of src/core/fx.ts). Downloads the
//! European Central Bank's public euro reference rates (a ZIP with one CSV: "Date,USD,JPY,…" then a line per day). Only this
//! public file is fetched; nothing about the person's data is sent. Rates are kept only for the currencies in use.
use crate::http::{HttpError, HttpRequest};
use crate::jobs::{JobCtx, ServiceTable};
use crate::AppError;
use flate2::read::DeflateDecoder;
use kb_core::jsstr::{js_number, js_trim};
use kb_core::{settings, Actor};
use kb_db::queries::export::ExportQueries;
use kb_db::{DbError, Queries, Store};
use kb_session::time::iso;
use serde_json::{json, Map, Value};
use std::io::Read;

const HISTORY_URL: &str = "https://www.ecb.europa.eu/stats/eurofxref/eurofxref-hist.zip";
/// The most a ZIP entry may unpack to (`MAX_OUTPUT` of src/core/unzip.ts).
const MAX_OUTPUT: u64 = 64 * 1024 * 1024;
/// `ECB_CURRENCIES` of src/shared/currency.ts.
const ECB_CURRENCIES: [&str; 30] = [
    "USD", "JPY", "BGN", "CZK", "DKK", "GBP", "HUF", "PLN", "RON", "SEK", "CHF", "ISK", "NOK", "TRY", "AUD", "BRL", "CAD", "CNY", "HKD",
    "IDR", "ILS", "INR", "KRW", "MXN", "MYR", "NZD", "PHP", "SGD", "THB", "ZAR",
];

pub(super) fn register(table: &mut ServiceTable) {
    table.add("fx.updateEcb", update_ecb);
}

fn bad_zip() -> AppError {
    AppError::new("zip.bad", "This ZIP file is damaged.")
}

fn u16_at(zip: &[u8], at: usize) -> Result<usize, AppError> {
    zip.get(at..at + 2).map(|b| usize::from(u16::from_le_bytes([b[0], b[1]]))).ok_or_else(AppError::failed)
}

fn u32_at(zip: &[u8], at: usize) -> Result<usize, AppError> {
    zip.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize).ok_or_else(AppError::failed)
}

/// `readZipEntry` (src/core/unzip.ts): the first file of a ZIP archive (stored or deflated) that `wanted` accepts, found through
/// the central directory.
fn read_zip_entry(zip: &[u8], wanted: impl Fn(&str) -> bool) -> Result<Option<Vec<u8>>, AppError> {
    // End of central directory record: signature 0x06054b50, within the last 64 KiB + 22 bytes.
    let lowest = zip.len().saturating_sub(65_557);
    let eocd = (lowest..=zip.len().saturating_sub(22)).rev().find(|&i| zip.len() >= 22 && u32_at(zip, i).is_ok_and(|s| s == 0x0605_4b50));
    let Some(eocd) = eocd else { return Err(AppError::new("zip.bad", "This is not a valid ZIP file.")) };
    let count = u16_at(zip, eocd + 10)?;
    let mut p = u32_at(zip, eocd + 16)?;
    for _ in 0..count {
        if p + 46 > zip.len() || u32_at(zip, p)? != 0x0201_4b50 {
            return Err(bad_zip());
        }
        let method = u16_at(zip, p + 10)?;
        let compressed = u32_at(zip, p + 20)?;
        let (name_len, extra_len, comment_len) = (u16_at(zip, p + 28)?, u16_at(zip, p + 30)?, u16_at(zip, p + 32)?);
        let local = u32_at(zip, p + 42)?;
        let name = String::from_utf8_lossy(zip.get(p + 46..p + 46 + name_len).unwrap_or_default()).into_owned();
        p += 46 + name_len + extra_len + comment_len;
        if !wanted(&name) {
            continue;
        }
        if u32_at(zip, local)? != 0x0403_4b50 {
            return Err(bad_zip());
        }
        let start = local + 30 + u16_at(zip, local + 26)? + u16_at(zip, local + 28)?;
        let data = zip.get(start.min(zip.len())..(start + compressed).min(zip.len())).unwrap_or_default();
        return match method {
            0 => Ok(Some(data.to_vec())),
            8 => {
                let mut out = Vec::new();
                let read = DeflateDecoder::new(data).take(MAX_OUTPUT + 1).read_to_end(&mut out);
                if read.is_err() || out.len() as u64 > MAX_OUTPUT {
                    return Err(AppError::failed());
                }
                Ok(Some(out))
            }
            _ => Err(AppError::new("zip.method", "This ZIP file uses an unsupported compression method.")),
        };
    }
    Ok(None)
}

/// A day's rate of one currency.
struct Rate {
    date: String,
    currency: String,
    per_eur: f64,
}

fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10 && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
}

/// `parseEcbCsv`: the rates of the currencies in `keep`; "N/A" and the like are left out.
fn parse_ecb_csv(text: &str, keep: &[String]) -> Result<Vec<Rate>, AppError> {
    let mut lines = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).filter(|l| !js_trim(l).is_empty());
    let Some(first) = lines.next() else { return Ok(Vec::new()) };
    let header: Vec<&str> = first.split(',').map(js_trim).collect();
    if header[0] != "Date" {
        return Err(AppError::new("fx.bad_file", "The ECB file was not in the expected format."));
    }
    let mut out = Vec::new();
    for line in lines {
        let cells: Vec<&str> = line.split(',').collect();
        let date = js_trim(cells[0]);
        if !is_iso_date(date) {
            continue;
        }
        for (i, currency) in header.iter().enumerate().skip(1) {
            if currency.is_empty() || !keep.iter().any(|k| k == currency) {
                continue;
            }
            let v = js_number(js_trim(cells.get(i).copied().unwrap_or_default()));
            if v.is_finite() && v > 0.0 {
                out.push(Rate { date: date.to_owned(), currency: (*currency).to_owned(), per_eur: v });
            }
        }
    }
    Ok(out)
}

fn download_error(why: &str) -> AppError {
    AppError::new("fx.download", format!("The ECB rates could not be downloaded ({why})."))
}

/// The downloaded ZIP, or `fx.download`.
fn download(ctx: &JobCtx) -> Result<Vec<u8>, AppError> {
    // `cache: 'no-store'` of the TypeScript app makes the browser engine send these two.
    let request = HttpRequest::get(HISTORY_URL).header("Cache-Control", "no-cache").header("Pragma", "no-cache");
    let response = match ctx.http().send(request) {
        Ok(response) => response,
        Err(HttpError::Cancelled) => return Err(AppError::new("job.cancelled", "The job was cancelled.")),
        Err(HttpError::Network(_)) => return Err(download_error("network error")),
        Err(e) => return Err(download_error(&e.to_string())),
    };
    ctx.cancel().check()?;
    if !(200..300).contains(&response.status) {
        return Err(download_error(&format!("HTTP {}", response.status)));
    }
    Ok(response.body)
}

fn update_ecb(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    kb_core::input::parse_input::<kb_core::input::Empty>(input)?;
    let wanted = ctx.with_core(|w| -> Result<Vec<String>, AppError> {
        let db = w.core().db()?;
        let main = settings::get_settings(db)?.get("currency").and_then(Value::as_str).unwrap_or("EUR").to_owned();
        let mut used: Vec<String> =
            db.fx_used_currencies(&main)?.into_iter().filter(|c| c != "EUR" && ECB_CURRENCIES.contains(&c.as_str())).collect();
        used.sort();
        Ok(used)
    })??;
    let rates = if wanted.is_empty() {
        Vec::new()
    } else {
        let zip = download(ctx)?;
        let csv = read_zip_entry(&zip, |n| n.to_lowercase().ends_with(".csv"))?
            .ok_or_else(|| AppError::new("fx.bad_file", "The ECB file was not in the expected format."))?;
        parse_ecb_csv(&String::from_utf8_lossy(&csv), &wanted)?
    };
    let status = ctx.with_core(move |w| -> Result<Value, AppError> {
        let now = iso(w.now_ms());
        let db = w.core().db()?;
        let before = db.ecb_rate_count()?;
        db.transaction::<_, DbError, _>(|s| {
            for r in &rates {
                if r.currency.len() == 3 && r.currency.bytes().all(|b| b.is_ascii_uppercase()) && r.per_eur > 0.0 && is_iso_date(&r.date) {
                    s.ecb_rate_store(&r.currency, &r.date, r.per_eur)?;
                }
            }
            Ok(())
        })?;
        db.reload_fx_rates()?;
        let added = db.ecb_rate_count()? - before;
        settings::update_settings(db, &Map::from_iter([("fxLastEcbUpdateAt".to_owned(), json!(now))]))?;
        db.audit_insert("user", "fx.updateEcb", "{}")?;
        let mut status = w.core().dispatch("fx.status", json!({}), Actor::User)?;
        status["added"] = json!(added);
        Ok(status)
    })??;
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keep(codes: &[&str]) -> Vec<String> {
        codes.iter().map(|c| (*c).to_owned()).collect()
    }

    /// A stored (method 0) ZIP with one file, as written by any archiver.
    fn stored_zip(name: &str, data: &[u8]) -> Vec<u8> {
        let mut z = Vec::new();
        z.extend([0x50, 0x4b, 3, 4, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend((data.len() as u32).to_le_bytes());
        z.extend((data.len() as u32).to_le_bytes());
        z.extend((name.len() as u16).to_le_bytes());
        z.extend([0, 0]);
        z.extend(name.as_bytes());
        z.extend(data);
        let directory = z.len() as u32;
        z.extend([0x50, 0x4b, 1, 2, 20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        z.extend((data.len() as u32).to_le_bytes());
        z.extend((data.len() as u32).to_le_bytes());
        z.extend((name.len() as u16).to_le_bytes());
        z.extend([0; 12]);
        z.extend(0u32.to_le_bytes());
        z.extend(name.as_bytes());
        let size = z.len() as u32 - directory;
        z.extend([0x50, 0x4b, 5, 6, 0, 0, 0, 0, 1, 0, 1, 0]);
        z.extend(size.to_le_bytes());
        z.extend(directory.to_le_bytes());
        z.extend([0, 0]);
        z
    }

    #[test]
    fn a_stored_entry_is_found_by_name() {
        let zip = stored_zip("eurofxref-hist.CSV", b"Date,USD\n");
        assert_eq!(read_zip_entry(&zip, |n| n.to_lowercase().ends_with(".csv")).unwrap(), Some(b"Date,USD\n".to_vec()));
        assert_eq!(read_zip_entry(&zip, |n| n.ends_with(".xml")).unwrap(), None);
    }

    #[test]
    fn something_that_is_no_zip_is_refused() {
        assert_eq!(read_zip_entry(b"<html>", |_| true).unwrap_err().code, "zip.bad");
        assert_eq!(read_zip_entry(&[], |_| true).unwrap_err().code, "zip.bad");
    }

    #[test]
    fn only_wanted_currencies_with_a_rate_are_read() {
        let csv = "Date,USD,JPY,GBP,\r\n2025-01-03,1.0350,N/A,0.83,\r\n\r\nnot a date,1,1,1\r\n2025-01-02,1.04,160,,\r\n";
        let rates = parse_ecb_csv(csv, &keep(&["USD", "GBP"])).unwrap();
        let got: Vec<_> = rates.iter().map(|r| (r.date.as_str(), r.currency.as_str(), r.per_eur)).collect();
        assert_eq!(got, [("2025-01-03", "USD", 1.035), ("2025-01-03", "GBP", 0.83), ("2025-01-02", "USD", 1.04)]);
    }

    #[test]
    fn a_file_without_the_date_header_is_refused_and_an_empty_one_has_no_rates() {
        assert_eq!(parse_ecb_csv("<?xml version=\"1.0\"?>\n<a/>", &keep(&["USD"])).err().unwrap().code, "fx.bad_file");
        assert!(parse_ecb_csv("\n \n", &keep(&["USD"])).unwrap().is_empty());
    }
}
