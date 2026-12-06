//! Offscreen screenshots of the screens (software renderer, no windowing system): `finora shot <screen> <light|dark> out.png`.
//! The same controller and data as the real window; the screens are put in place synchronously.
use crate::{
    app, arg, flag, pages, pick_service, prefs::Prefs, service_from, today_from, view, App, DateCheck, Kind, Lock, MoveState, Rules,
    SettingsState, SetupState,
};
use kb_service::LoadStep;
use kb_ui::shot;
use serde_json::json;
use slint::ComponentHandle;
use std::path::PathBuf;

fn point(text: &str) -> (f32, f32) {
    let (x, y) = text.split_once(',').unwrap_or(("0", "0"));
    (x.trim().parse().unwrap_or(0.0), y.trim().parse().unwrap_or(0.0))
}

pub fn run(args: &[String]) -> i32 {
    let positional: Vec<&String> = args
        .iter()
        .skip(1)
        .enumerate()
        .filter(|(i, a)| {
            !a.starts_with("--")
                && !(*i > 0
                    && matches!(
                        args[*i].as_str(),
                        "--scale"
                            | "--width"
                            | "--height"
                            | "--tab"
                            | "--keys"
                            | "--hold"
                            | "--hover"
                            | "--lang"
                            | "--inset"
                            | "--today"
                            | "--password"
                            | "--page"
                            | "--row"
                    ))
        })
        .map(|(_, a)| a)
        .collect();
    let [screen, theme, out, ..] = positional.as_slice() else {
        eprintln!("usage: finora shot <screen> <light|dark> <out.png> [--scale 2] [--width 1440] [--height 900] [--tab N] [--keys K,K] [--hold X,Y] [--hover X,Y] [--lang en] [--inset 148] [--today 2026-11-15] [--password TEXT] [--page NAME] [--row N] [--intro]");
        return 2;
    };
    let num = |name: &str, default: f32| arg(args, name).and_then(|v| v.parse().ok()).unwrap_or(default);
    let narrow = screen.as_str() == "overview-start-narrow";
    let (width, height, scale) =
        (num("--width", if narrow { 780.0 } else { 1440.0 }) as u32, num("--height", 900.0) as u32, num("--scale", 2.0));
    let window = shot::install();
    let ui = App::new().expect("ui");
    kb_ui::wire_rules!(&ui);
    let mut service_args = args.to_vec();
    if matches!(screen.as_str(), "overview" | "loading" | "accounts" | "accounts-form") {
        service_args.extend(["--state".into(), "unlocked".into()]);
    }
    // These screens need the answers of the real core (a seeded temporary database).
    if matches!(screen.as_str(), "setup-twofactor" | "security" | "settings-general" | "overview-start" | "overview-start-narrow") {
        service_args.extend(["--service".into(), "core-temp".into(), "--state".into(), "unlocked".into()]);
    }
    if screen.starts_with("lock-device") {
        service_args.extend(["--mode".into(), "device".into(), "--device".into(), "windows-hello".into()]);
    }
    // The screens are drawn from the fixtures unless a real service is asked for.
    let kind = pick_service(&service_args, false, false).unwrap_or(Kind::Fixture);
    let service = match service_from(
        &service_args,
        kind,
        &std::env::temp_dir().join("finora-shot"),
        Default::default(),
        std::sync::Arc::new(kb_service::NoOpLog),
    ) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let mut prefs = Prefs { theme: theme.to_string(), language: arg(args, "--lang").unwrap_or_else(|| "en".into()), ..Prefs::default() };
    prefs.last_auth = None;
    let today = arg(args, "--today").map_or((2026, 11, 15), |_| today_from(args));
    let cfg = app::Config {
        data_dir: std::env::temp_dir().join("finora-shot"),
        today,
        #[cfg(feature = "dev-start")]
        fake_device: false,
        caption_inset: num("--inset", 148.0),
        device_in_service: false,
    };
    let ctl = app::Ctl::attach(&ui, service.clone(), cfg, &prefs);
    ctl.set_theme(&ui, theme.as_str() == "dark");

    let open_page = |page: &str, tab: i32| {
        ui.global::<SettingsState>().set_tab(tab);
        pages::show(&ctl, &ui, page);
        ui.global::<crate::ShellState>().set_page(page.into());
        ui.set_screen("shell".into());
    };
    let status_with = |mode: &str, device: Option<&str>, two_factor: bool| json!({ "state": "locked", "mode": mode, "device": device, "twoFactor": two_factor, "rememberedUntil": null, "throttleSeconds": 0, "keyProtection": "os", "deviceChecking": false });
    let status = |mode: &str, device: Option<&str>| status_with(mode, device, false);
    match screen.as_str() {
        "lock-password" => ctl.show_lock(&ui, &status("password", None)),
        "lock-device" => ctl.show_lock(&ui, &status("device", Some("windows-hello"))),
        "lock-password-code" => ctl.show_lock(&ui, &status_with("password", None, true)),
        "lock-device-code" => ctl.show_lock(&ui, &status_with("device", Some("windows-hello"), true)),
        "lock-error" => {
            ctl.show_lock(&ui, &status("password", None));
            let lock = ui.global::<Lock>();
            lock.set_error("That password is wrong.".into());
            lock.set_throttle("Too many attempts. Wait 10 seconds.".into());
        }
        "lock-busy" => {
            ctl.show_lock(&ui, &status("password", None));
            let lock = ui.global::<Lock>();
            lock.set_busy(true);
            lock.set_password("correct horse battery 12".into());
        }
        "setup" | "setup-password" | "setup-recovery" => {
            ctl.show_setup(&ui, &json!({ "device": "windows-hello", "keyProtection": "os", "deviceChecking": false }));
            let setup = ui.global::<SetupState>();
            if screen.as_str() != "setup" {
                setup.set_step("password".into());
                let pw = arg(args, "--password").unwrap_or_else(|| "kraan-tulp-Ober-7-fiets".into());
                setup.set_password_a(pw.clone().into());
                setup.set_password_b(pw.clone().into());
                ctl.password_edited(&pw);
            }
            if screen.as_str() == "setup-recovery" {
                ctl.show_recovery(&ui, "ABCD-EFGH-JKLM-NPQR-STUV-WXYZ-2345-6789");
                setup.set_step("recovery".into());
            }
        }
        "move-how" | "move-open" | "move-busy" | "move-key" | "move-done" => {
            ctl.show_setup(&ui, &json!({ "device": "windows-hello", "keyProtection": "os", "deviceChecking": false }));
            ui.global::<SetupState>().set_move_found(true);
            ui.global::<SetupState>().set_step("move".into());
            let st = ui.global::<MoveState>();
            st.set_safety_folder(true);
            let step = screen.trim_start_matches("move-");
            st.set_step(step.into());
            let cat = &ctl.cat;
            match step {
                "open" | "busy" => {
                    st.set_file_name(format!("export-2026-11-10_143012.{}", kb_legacy::EXTENSION).into());
                    st.set_file_info(
                        cat.tv("move.fileInfo", &[("kind", &cat.t("transfer.kindExport")), ("date", "10 Nov 2026, 14:30")]).into(),
                    );
                    st.set_old_warning(cat.tn("move.oldFile", Some(5), &[]).into());
                    st.set_two_factor(true);
                    st.set_has_password(true);
                    st.set_busy_text(cat.t("move.checking").into());
                    st.set_busy_value(2.0 / 3.0);
                }
                "key" => ctl.show_recovery(&ui, "ABCD-EFGH-JKLM-NPQR-STUV-WXYZ-2345-6789"),
                "done" => {
                    st.set_done_body(
                        cat.tv(
                            "move.doneBody",
                            &[
                                ("transactions", &cat.tn("move.countTransactions", Some(1284), &[])),
                                ("accounts", &cat.tn("move.countAccounts", Some(4), &[])),
                            ],
                        )
                        .into(),
                    );
                    let notes = [cat.t("move.doneTwoFactor"), cat.t("move.doneKasboek")];
                    st.set_done_notes(slint::ModelRc::new(slint::VecModel::from(
                        notes.into_iter().map(slint::SharedString::from).collect::<Vec<_>>(),
                    )));
                }
                _ => {}
            }
        }
        "move-dialog" => {
            open_page("settings", 2);
            let st = ui.global::<MoveState>();
            let cat = &ctl.cat;
            st.set_replacing(true);
            st.set_step("open".into());
            st.set_format("legacy".into());
            st.set_file_name(format!("export-2026-11-10_143012.{}", kb_legacy::EXTENSION).into());
            st.set_file_info(cat.tv("move.fileInfo", &[("kind", &cat.t("transfer.kindExport")), ("date", "10 Nov 2026, 14:30")]).into());
            st.set_old_warning(cat.tn("move.oldFile", Some(5), &[]).into());
            st.set_two_factor(true);
            st.set_has_password(true);
            st.set_dialog_open(true);
        }
        "move-dialog-busy" => {
            open_page("settings", 2);
            let st = ui.global::<MoveState>();
            st.set_replacing(true);
            st.set_step("busy".into());
            st.set_file_name("export.old".into());
            st.set_busy_text(ctl.cat.t("move.checking").into());
            st.set_busy_value(2.0 / 3.0);
            st.set_dialog_open(true);
        }
        "lock-move" => {
            ctl.show_lock(&ui, &status("password", None));
            ui.global::<Lock>().set_move_link(true);
        }
        "setup-twofactor" => {
            ctl.show_setup(&ui, &json!({ "device": "windows-hello", "keyProtection": "os", "deviceChecking": false }));
            ui.global::<SetupState>().set_step("twofactor".into());
            ctl.show_totp(&ui, kb_service::block_on(service.invoke("auth.totpBegin", json!({}))));
        }
        "security" => {
            let call = |op: &str| kb_service::block_on(service.invoke(op, json!({})));
            ctl.show_security(&ui, &call("auth.status").unwrap_or_default());
            open_page("settings", 1);
        }
        // The stubs of the pages not ported yet: the page, a tab of Settings (the order of pages.slint), the assistant panel
        // (open next to a page) and the welcome screen.
        "transactions" | "budgets" | "recurring" | "goals" | "year" | "accounts" | "import" => open_page(screen.as_str(), 0),
        "settings-general" => {
            open_page("settings", 0);
            pages::settings::appearance::load_now(&ctl, &ui);
            pages::settings::currencies::load_now(&ctl, &ui);
        }
        "accounts-form" => {
            open_page("accounts", 0);
            let account = arg(args, "--row")
                .and_then(|r| r.parse::<usize>().ok())
                .and_then(|r| kb_service::block_on(service.invoke("accounts.list", json!({}))).ok()?.get(r).cloned());
            let settings = kb_service::block_on(service.invoke("settings.get", json!({}))).unwrap_or_default();
            let intro = args.iter().any(|a| a == "--intro").then(|| ctl.cat.t("accounts.firstHint"));
            ctl.begin_account_form(pages::accounts::form::FormRequest { account, intro, then: None }, &settings);
        }
        "settings-data" => open_page("settings", 2),
        "settings-assistant" => open_page("settings", 3),
        "settings-about" => open_page("settings", 4),
        "assistant" => {
            open_page("transactions", 0);
            ui.global::<crate::ShellState>().set_assistant_open(true);
        }
        "welcome" => {
            pages::show(&ctl, &ui, "welcome");
            ui.set_screen("welcome".into());
        }
        "loading" => {
            ctl.progress(&ui, LoadStep::Opening, 1, 1);
            ctl.progress(&ui, LoadStep::Transactions, 3, 4);
            ui.set_screen("loading".into());
        }
        // The Get started view: the real core on an empty book (its two seeded accounts hold no transaction).
        "overview" | "overview-start" | "overview-start-narrow" => {
            let data = view::fetch(service.as_ref(), today.0, today.1, &mut |_, _, _| {});
            ctl.show_overview(&ui, data, flag(args, "--all-tips"));
            if let Some(page) = arg(args, "--page") {
                ui.global::<crate::ShellState>().set_page(page.into());
            }
            ui.set_screen("shell".into());
        }
        other => {
            eprintln!("unknown screen {other:?}");
            return 2;
        }
    }
    shot::open(&window, &ui, width, height, scale);
    for _ in 0..arg(args, "--tab").and_then(|n| n.parse().ok()).unwrap_or(0) {
        shot::press(&window, "Tab");
    }
    for key in arg(args, "--keys").iter().flat_map(|k| k.split(',')) {
        shot::press(&window, key.trim());
    }
    if let Some(p) = arg(args, "--hover") {
        let (x, y) = point(&p);
        shot::hover(&window, x, y);
    }
    if let Some(p) = arg(args, "--hold") {
        let (x, y) = point(&p);
        shot::mouse_down(&window, x, y);
    }
    shot::write_png(&window, &PathBuf::from(out.as_str()));
    0
}
