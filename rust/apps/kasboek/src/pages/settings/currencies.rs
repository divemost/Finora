//! Settings -> Currencies: the main currency, the currencies in use with their latest rate, the ECB download, automatic updates
//! and the rates typed in (`fx.*`, `settings.*`).
use super::appearance::cat;
use super::formats::number;
use crate::app::{s, with, Ctl};
use crate::format::Formats;
use crate::{App, CurrenciesState, CurrencyItem, RateItem};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;

const CONTRACT: &str = include_str!("../../../../../crates/kb-core/contract.json");

/// Every currency code the operations accept (`enums.currencies` of the contract).
pub fn all_currencies() -> &'static [String] {
    static LIST: OnceLock<Vec<String>> = OnceLock::new();
    LIST.get_or_init(|| {
        let contract: Value = serde_json::from_str(CONTRACT).unwrap_or_default();
        contract["enums"]["currencies"]
            .as_array()
            .map(|l| l.iter().filter_map(|c| c.as_str().map(str::to_string)).collect())
            .unwrap_or_default()
    })
}

pub fn code_index(code: &str) -> i32 {
    all_currencies().iter().position(|c| c == code).map_or(-1, |i| i as i32)
}

thread_local! {
    /// The manual rates on screen (currency, date) by row, for Remove; and the currencies in use, for the form's first choice.
    static RATES: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
    static USED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub fn wire(_ctl: &Rc<Ctl>, ui: &App) {
    let st = ui.global::<CurrenciesState>();
    st.set_codes(ModelRc::new(VecModel::from(all_currencies().iter().map(s).collect::<Vec<_>>())));
    st.on_main_chosen(|i| {
        with(|c| {
            let code = all_currencies().get(i as usize).cloned().unwrap_or_default();
            c.run("settings.update", json!({ "currency": code }), |c, ui, res| {
                if let Err(e) = res {
                    c.toast("error", c.err_text(&e));
                    show(c, ui);
                }
            })
        })
    });
    // `fx.updateEcb` is B3's: until it is served the answer is the "not available" text of the operation.
    st.on_download(|| with(|c| c.download_rates()));
    st.on_auto_toggled(|on| {
        with(|c| {
            c.run("settings.update", json!({ "fxAutoUpdate": on }), |c, ui, res| {
                if let Err(e) = res {
                    c.toast("error", c.err_text(&e));
                    show(c, ui);
                }
            })
        })
    });
    st.on_add_rate(|| with(|c| c.open_rate_form()));
    st.on_remove_rate(|i| with(|c| c.remove_rate(i as usize)));
    st.on_rate_edited(|| with(|c| c.rate_edited()));
    st.on_rate_save(|| with(|c| c.save_rate()));
    st.on_rate_cancel(|| with(|c| c.close_rate_form()));
}

pub fn show(ctl: &Ctl, _ui: &App) {
    let (service, weak) = (ctl.service.clone(), ctl.ui.clone());
    std::thread::spawn(move || {
        let call = |op: &str| kb_service::block_on(service.invoke(op, json!({})));
        let answers = (call("settings.get"), call("fx.status"), call("fx.rates"));
        let _ = weak.upgrade_in_event_loop(move |ui| {
            with(|c| {
                if let (Ok(settings), Ok(status), Ok(rates)) = answers {
                    c.show_currencies(&ui, &settings, &status, &rates);
                }
            })
        });
    });
}

/// The same, now (the screenshots have no event loop).
pub fn load_now(ctl: &Ctl, ui: &App) {
    let call = |op: &str| kb_service::block_on(ctl.service.invoke(op, json!({})));
    if let (Ok(settings), Ok(status), Ok(rates)) = (call("settings.get"), call("fx.status"), call("fx.rates")) {
        ctl.show_currencies(ui, &settings, &status, &rates);
    }
}

pub fn on_data_changed(ctl: &Rc<Ctl>, ui: &App) {
    show(ctl, ui);
}

/// "1 EUR = 1,0800 USD".
pub fn rate_text(f: &Formats, currency: &str, per_eur: f64) -> String {
    format!("1 EUR = {} {currency}", number(f, per_eur, if per_eur >= 100.0 { 2 } else { 4 }))
}

/// Parses what is typed as a rate or a percentage: a comma counts as the decimal point; only finite numbers.
pub fn parse_number(text: &str) -> Option<f64> {
    text.trim().replace(',', ".").parse::<f64>().ok().filter(|n| n.is_finite())
}

impl Ctl {
    pub fn show_currencies(&self, ui: &App, settings: &Value, status: &Value, rates: &Value) {
        let cat = cat(self);
        let f = self.fmt.borrow().clone();
        let st = ui.global::<CurrenciesState>();
        st.set_main_index(code_index(settings["currency"].as_str().unwrap_or("EUR")));
        st.set_auto_update(settings["fxAutoUpdate"].as_bool().unwrap_or(false));
        let mut used = Vec::new();
        let items: Vec<CurrencyItem> = status["currencies"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| {
                let code = c["currency"].as_str().unwrap_or("");
                used.push(code.to_string());
                let latest = &c["latest"];
                let hint = match latest["perEur"].as_f64() {
                    Some(per_eur) => {
                        let source = cat.t(if latest["source"] == "ecb" { "fx.sourceEcb" } else { "fx.sourceManual" });
                        let mut h =
                            format!("{} · {} · {source}", rate_text(&f, code, per_eur), f.date(latest["date"].as_str().unwrap_or("")));
                        if !c["coversOldest"].as_bool().unwrap_or(true) {
                            h = format!("{h} · {}", cat.t("fx.olderThanRates"));
                        }
                        h
                    }
                    None => cat.t("fx.noRate"),
                };
                CurrencyItem { code: s(code), hint: s(hint), converted: latest.is_object() }
            })
            .collect();
        USED.with(|u| *u.borrow_mut() = used);
        st.set_items(ModelRc::new(VecModel::from(items)));
        // The last download: only the date (the time of the person's clock needs the time zone, which this app does not read yet).
        st.set_ecb_hint(s(match status["lastEcbUpdateAt"].as_str() {
            Some(at) => cat.tv("fx.ecbLast", &[("date", &f.date(at.get(..10).unwrap_or(at)))]),
            None => cat.t("fx.ecbHint"),
        }));
        let mut keys = Vec::new();
        let list: Vec<RateItem> = rates
            .as_array()
            .into_iter()
            .flatten()
            .map(|r| {
                let (code, date) = (r["currency"].as_str().unwrap_or(""), r["date"].as_str().unwrap_or(""));
                keys.push((code.to_string(), date.to_string()));
                let label = rate_text(&f, code, r["perEur"].as_f64().unwrap_or(0.0));
                RateItem { remove_description: s(format!("{label}, {}", f.date(date))), label: s(label), hint: s(f.date(date)) }
            })
            .collect();
        RATES.with(|r| *r.borrow_mut() = keys);
        st.set_rates(ModelRc::new(VecModel::from(list)));
    }

    fn download_rates(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.global::<CurrenciesState>().set_downloading(true);
        self.run("fx.updateEcb", json!({}), |c, ui, res| {
            ui.global::<CurrenciesState>().set_downloading(false);
            match res {
                Ok(r) => {
                    let added = r["added"].as_i64().unwrap_or(0);
                    c.toast("info", cat(c).tn("fx.downloaded", Some(added), &[]));
                    show(c, ui);
                }
                Err(e) => c.toast("error", c.err_text(&e)),
            }
        });
    }

    fn remove_rate(&self, row: usize) {
        let Some((currency, date)) = RATES.with(|r| r.borrow().get(row).cloned()) else { return };
        self.run("fx.deleteRate", json!({ "currency": currency, "date": date }), |c, ui, res| match res {
            Ok(_) => show(c, ui),
            Err(e) => c.toast("error", c.err_text(&e)),
        });
    }

    fn open_rate_form(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let first = USED.with(|u| u.borrow().first().cloned()).unwrap_or_else(|| "USD".into());
        let st = ui.global::<CurrenciesState>();
        st.set_rate_currency_index(code_index(&first));
        let today = format!("{:04}-{:02}-{:02}", self.cfg.today.0, self.cfg.today.1, self.cfg.today.2);
        st.set_rate_example(s(&today));
        st.set_rate_date(s(today));
        st.set_rate_per_eur(s(""));
        st.set_rate_error(s(""));
        st.set_rate_busy(false);
        st.set_dialog_open(true);
        self.rate_edited();
    }

    fn close_rate_form(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<CurrenciesState>().set_dialog_open(false);
        }
    }

    /// The form's label and whether it can be saved: a rate above zero, for a currency other than the euro, from a date.
    fn rate_edited(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<CurrenciesState>();
        let code = all_currencies().get(st.get_rate_currency_index().max(0) as usize).cloned().unwrap_or_default();
        st.set_rate_label(s(cat(self).tv("fx.perEur", &[("currency", &code)])));
        let rate = parse_number(&st.get_rate_per_eur()).unwrap_or(0.0);
        st.set_rate_can_save(rate > 0.0 && code != "EUR" && !code.is_empty() && !st.get_rate_date().is_empty());
        st.set_rate_error(s(""));
    }

    fn save_rate(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<CurrenciesState>();
        let currency = all_currencies().get(st.get_rate_currency_index().max(0) as usize).cloned().unwrap_or_default();
        let per_eur = parse_number(&st.get_rate_per_eur()).unwrap_or(0.0);
        st.set_rate_busy(true);
        let input = json!({ "currency": currency, "date": st.get_rate_date().as_str(), "perEur": per_eur });
        self.run("fx.setRate", input, |c, ui, res| {
            let st = ui.global::<CurrenciesState>();
            st.set_rate_busy(false);
            match res {
                Ok(_) => {
                    c.toast("info", cat(c).t("fx.rateSaved"));
                    st.set_dialog_open(false);
                    show(c, ui);
                }
                Err(e) => st.set_rate_error(s(c.err_text(&e))),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kb_service::{block_on, AppService, CoreService};

    #[test]
    fn a_rate_is_added_and_removed_through_the_core() {
        let svc = CoreService::temporary(true).unwrap();
        let call = |op: &str, input: Value| block_on(svc.invoke(op, input));
        assert!(all_currencies().iter().any(|c| c == "USD"));
        assert_eq!(parse_number("1,08"), Some(1.08));
        assert_eq!(parse_number("x"), None);
        call("fx.setRate", json!({ "currency": "USD", "date": "2026-11-01", "perEur": parse_number("1,0800") })).unwrap();
        let rates = call("fx.rates", json!({})).unwrap();
        assert_eq!(rates[0]["currency"], "USD");
        let f = Formats::default();
        assert_eq!(rate_text(&f, "USD", 1.08), "1 EUR = 1,0800 USD");
        assert_eq!(rate_text(&f, "JPY", 161.5), "1 EUR = 161,50 JPY");
        let status = call("fx.status", json!({})).unwrap();
        assert_eq!(status["main"], "EUR");
        // The euro has no rate of its own.
        assert_eq!(call("fx.setRate", json!({ "currency": "EUR", "date": "2026-11-01", "perEur": 1.0 })).unwrap_err().code, "fx.eur");
        call("fx.deleteRate", json!({ "currency": "USD", "date": "2026-11-01" })).unwrap();
        assert_eq!(call("fx.rates", json!({})).unwrap().as_array().unwrap().len(), 0);
    }
}
