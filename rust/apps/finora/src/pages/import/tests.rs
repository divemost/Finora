//! The page against the real core on a temporary database, driven through the callbacks of `ImportState` the way the controls call
//! them, with invented CSV and CAMT files and a `FakeDesktop` for the open dialog. There is no event loop in a test: the answers of
//! the background calls come back through the queue of `hook`, which the test empties (`pump`). Also here, ignored by default: the
//! screenshots (`P4_SHOTS=dir P4_THEME=light|dark P4_LANG=en|de`).
use super::*;
use crate::app::{Config, Ctl};
use crate::prefs::Prefs;
use crate::testkit::hook;
use crate::{AccountFormState, DateCheck};
use kb_service::{block_on, CoreService, FakeDesktop};
use kb_ui::shot;
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::Model;
use std::path::PathBuf;

struct Harness {
    ui: App,
    window: Rc<MinimalSoftwareWindow>,
    ctl: Rc<Ctl>,
    service: Arc<dyn AppService>,
    dir: tempfile::TempDir,
}

impl Harness {
    fn new(theme: &str, lang: &str) -> Self {
        Self::with_reader(theme, lang, None)
    }

    /// With the program that reads PDF files (the app's own binary, next to the test binaries: `cargo test` builds it for the tests
    /// of `tests/`); the service starts the test binary itself otherwise, which is no reader.
    fn with_reader(theme: &str, lang: &str, reader: Option<PathBuf>) -> Self {
        let service: Arc<dyn AppService> = Arc::new(CoreService::temporary_with_reader(true, reader).expect("service"));
        let window = crate::testkit::window();
        let ui = App::new().expect("ui");
        kb_ui::wire_rules!(&ui);
        let prefs = Prefs { theme: theme.into(), language: lang.into(), ..Prefs::default() };
        let cfg = Config {
            data_dir: std::env::temp_dir().join("finora-p4-test"),
            today: (2026, 11, 15),
            #[cfg(feature = "dev-start")]
            fake_device: false,
            caption_inset: 148.0,
            device_in_service: false,
        };
        let ctl = Ctl::attach(&ui, service.clone(), cfg, &prefs);
        ctl.set_theme(&ui, theme == "dark");
        hook::install();
        Self { ui, window, ctl, service, dir: tempfile::tempdir().expect("dir") }
    }

    fn open(&self) {
        crate::pages::show(&self.ctl, &self.ui, "import");
        self.ui.global::<ShellState>().set_page("import".into());
        self.ui.set_screen("shell".into());
        hook::pump();
    }

    fn state(&self) -> ImportState<'_> {
        self.ui.global::<ImportState>()
    }

    fn call(&self, op: &'static str, input: Value) -> Value {
        block_on(self.service.invoke(op, input)).unwrap_or_else(|e| panic!("{op}: {}", e.message))
    }

    /// Writes a file and lets the open dialog answer with it.
    fn offer(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        with_page(|p| *p.desktop.borrow_mut() = Arc::new(FakeDesktop::new(vec![Some(path.clone())])));
        path
    }

    fn choose(&self, name: &str, bytes: &[u8]) {
        self.offer(name, bytes);
        self.state().invoke_choose_clicked();
        hook::pump();
    }

    fn rows(&self) -> usize {
        self.state().get_rows().row_count()
    }

    fn labels(&self) -> Vec<String> {
        let rows = self.state().get_rows();
        (0..rows.row_count()).filter_map(|i| rows.row_data(i)).map(|r| r.label.to_string()).collect()
    }

    fn transactions(&self) -> Value {
        self.call("transactions.list", json!({ "limit": 500 }))
    }
}

const CSV: &str = "Date;Amount;Description;Counterparty;Account\n\
03/11/2026;-12,50;PAYMENT BAKERY BE71096123456769;Bakery;BE71096123456769\n\
05/11/2026;2500,00;SALARY NOVEMBER;Employer;\n\
31/13/2026;-8,00;COFFEE;Cafe;\n\
09/11/2026;-45,10;GROCERIES;Supermarket;\n";

/// Columns the detection cannot name.
const PLAIN: &str = "A;B;C\n03/11/2026;-12,50;BAKERY\n05/11/2026;2500,00;SALARY\n";

const CAMT: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Document xmlns=\"urn:iso:std:iso:20022:tech:xsd:camt.053.001.02\"><BkToCstmrStmt><Stmt>\
<Acct><Id><IBAN>BE68539007547034</IBAN></Id><Ccy>EUR</Ccy></Acct>\
<Bal><Tp><CdOrPrtry><Cd>OPBD</Cd></CdOrPrtry></Tp><Amt Ccy=\"EUR\">1000.00</Amt><CdtDbtInd>CRDT</CdtDbtInd><Dt><Dt>2026-03-01</Dt></Dt></Bal>\
<Bal><Tp><CdOrPrtry><Cd>CLBD</Cd></CdOrPrtry></Tp><Amt Ccy=\"EUR\">954.90</Amt><CdtDbtInd>CRDT</CdtDbtInd><Dt><Dt>2026-03-31</Dt></Dt></Bal>\
<Ntry><Amt Ccy=\"EUR\">45.10</Amt><CdtDbtInd>DBIT</CdtDbtInd><Sts>BOOK</Sts><BookgDt><Dt>2026-03-04</Dt></BookgDt><NtryDtls><TxDtls><RltdPties><Cdtr><Nm>Boulangerie Dupont</Nm></Cdtr></RltdPties><RmtInf><Ustrd>Pain</Ustrd></RmtInf></TxDtls></NtryDtls></Ntry>\
</Stmt></BkToCstmrStmt></Document>";

#[test]
fn a_csv_is_read_fixed_committed_and_undone() {
    crate::testkit::run(|| {
        let h = Harness::new("light", "en");
        h.open();
        let state = h.state();
        assert_eq!(state.get_view(), "start");
        assert!(state.get_has_accounts());
        assert_eq!(state.get_accounts().row_count(), 2);
        h.choose("november.csv", CSV.as_bytes());
        assert_eq!(state.get_view(), "review");
        assert!(!state.get_busy());
        assert!(state.get_subtitle().contains("november.csv → Everyday account"), "{}", state.get_subtitle());
        // The problem row is the one shown first.
        assert_eq!(h.rows(), 1);
        let label = h.labels().remove(0);
        assert!(label.contains("Unreadable") && label.contains("Problem") && label.contains("date not readable"), "{label}");
        assert!(state.get_commit_text().contains("3 transactions"), "{}", state.get_commit_text());
        state.invoke_filter_picked(0);
        assert_eq!(h.rows(), 4);
        // The account number of the description is masked while numbers are hidden.
        assert!(h.labels()[0].contains("BE") && !h.labels()[0].contains("096123456769"), "{}", h.labels()[0]);

        // Fix the date of the problem row (the filter drops back to the problem rows).
        state.set_filter_index(3);
        state.invoke_filter_picked(3);
        assert_eq!(h.rows(), 1);
        state.invoke_activated(0);
        assert!(state.get_row_open());
        assert_eq!(state.get_row_title(), "Fix the date");
        assert_eq!(state.get_row_date(), "");
        assert!(state.invoke_amount_ok("-8,00".into()) && !state.invoke_amount_ok("abc".into()));
        state.invoke_row_save("2026-11-07".into(), "-8,00".into(), 0);
        hook::pump();
        assert!(!state.get_row_open());
        assert_eq!(h.rows(), 0, "no problem is left");
        assert!(state.get_commit_text().contains("4 transactions"), "{}", state.get_commit_text());

        // Skip one row with its box, then commit.
        state.invoke_filter_picked(0);
        assert_eq!(state.get_selected_count(), 4);
        assert!(state.invoke_is_selected(1));
        state.invoke_select(1, false, true);
        hook::pump();
        assert!(!state.invoke_is_selected(1));
        assert!(state.get_commit_text().contains("3 transactions"));
        state.invoke_commit_clicked();
        hook::pump();
        assert_eq!(state.get_view(), "start");
        assert!(state.get_done_visible());
        assert!(state.get_done_text().contains("3 transactions imported"), "{}", state.get_done_text());
        assert_eq!(state.get_batches().row_count(), 1);
        let items = h.transactions()["items"].as_array().unwrap().len();
        assert_eq!(items, 3);

        // Undo asks first.
        state.invoke_done_undo();
        assert!(state.get_undo_open());
        assert!(state.get_undo_message().contains("3 transactions"), "{}", state.get_undo_message());
        state.invoke_undo_cancelled();
        assert_eq!(h.transactions()["items"].as_array().unwrap().len(), 3);
        state.invoke_batch_undo(0);
        state.invoke_undo_confirmed();
        hook::pump();
        assert!(!state.get_undo_open() && !state.get_done_visible());
        assert_eq!(h.transactions()["items"].as_array().unwrap().len(), 0);
        assert!(state.get_batches().iter().all(|b| !b.can_undo), "nothing is left to undo");

        // The same file again: everything is new again, and "Cancel" closes the import.
        h.choose("november.csv", CSV.as_bytes());
        assert_eq!(state.get_view(), "review");
        state.invoke_cancel_clicked();
        hook::pump();
        assert_eq!(state.get_view(), "start");
        assert!(h.call("import.current", json!({})).is_null());
    });
}

#[test]
fn the_columns_are_chosen_when_the_file_has_none() {
    crate::testkit::run(|| {
        let h = Harness::new("light", "en");
        h.open();
        let state = h.state();
        h.choose("plain.csv", PLAIN.as_bytes());
        assert_eq!(state.get_view(), "review");
        assert_eq!(state.get_map_instance().row_count(), 1, "the dialog opens by itself");
        assert_eq!(state.get_map_fields().row_count(), 13);
        assert_eq!(state.get_map_choices().row_count(), 4);
        assert!(state.get_map_choices().row_data(1).unwrap().contains("A · A"), "{:?}", state.get_map_choices().row_data(1));
        state.invoke_map_field(0, 1);
        state.invoke_map_field(1, 2);
        state.invoke_map_desc_toggled(2, true);
        state.invoke_map_date_order_picked(0);
        state.invoke_map_decimal_picked(0);
        assert!(state.get_map_valid());
        state.invoke_map_apply();
        hook::pump();
        assert_eq!(state.get_map_instance().row_count(), 0);
        assert!(state.get_has_mapping());
        state.invoke_filter_picked(0);
        assert_eq!(h.rows(), 2);
        assert!(h.labels()[0].starts_with("03/11/2026, BAKERY") && h.labels()[0].contains("minus €12,50"), "{}", h.labels()[0]);
        // Flip the signs in one step: the amounts change sign.
        state.invoke_columns_clicked();
        assert_eq!(state.get_map_instance().row_count(), 1);
        assert_eq!(state.get_map_values().row_data(1), Some(2));
        state.invoke_map_invert_toggled(true);
        state.invoke_map_apply();
        hook::pump();
        assert!(h.labels()[0].contains("€12,50") && !h.labels()[0].contains("minus"), "{}", h.labels()[0]);
        // Reset starts the dialog again from the mapping of the import.
        state.invoke_columns_clicked();
        state.invoke_map_invert_toggled(false);
        state.invoke_map_reset();
        assert!(state.get_map_invert());
        state.invoke_map_close();
        assert_eq!(state.get_map_instance().row_count(), 0);
    });
}

#[test]
fn an_xml_statement_is_read_and_its_balance_agrees() {
    crate::testkit::run(|| {
        let h = Harness::new("light", "en");
        h.open();
        let state = h.state();
        h.choose("statement.xml", CAMT.as_bytes());
        assert_eq!(state.get_view(), "review");
        assert!(state.get_subtitle().contains("XML"), "{}", state.get_subtitle());
        assert_eq!(state.get_banner(), "The amounts add up to the closing balance on the statement.");
        assert!(!state.get_banner_warn());
        state.invoke_filter_picked(0);
        assert_eq!(h.rows(), 1);
        assert!(h.labels()[0].contains("Boulangerie Dupont"), "{}", h.labels()[0]);
        // A row the person skips is no longer imported, and the header box includes it again.
        state.invoke_row_action(0, 2);
        hook::pump();
        assert!(!state.get_can_commit());
        state.invoke_select_all(true);
        hook::pump();
        assert!(state.get_can_commit());
        state.invoke_commit_clicked();
        hook::pump();
        assert_eq!(h.transactions()["items"][0]["counterpartyName"], "Boulangerie Dupont");
        assert!(state.get_done_lines().row_count() >= 1);
    });
}

#[test]
fn a_file_that_cannot_be_imported_says_why_and_a_cancelled_dialog_says_nothing() {
    crate::testkit::run(|| {
        // The PDF goes to a reader that does not exist: `import.pdf_reader_unavailable`, and the page is back at the start.
        let h = Harness::with_reader("light", "en", Some(PathBuf::from("/nonexistent/kb-reader")));
        h.open();
        let state = h.state();
        // Cancelled: the queue of the fake desktop is empty.
        with_page(|p| *p.desktop.borrow_mut() = Arc::new(FakeDesktop::new(vec![None])));
        state.invoke_choose_clicked();
        assert_eq!(state.get_view(), "start");
        assert!(!state.get_busy());
        h.choose("statement.pdf", b"%PDF-1.4 invented");
        assert_eq!(state.get_view(), "start");
        assert!(!state.get_busy());
        h.choose("empty.csv", b"");
        assert_eq!(state.get_view(), "start");
        assert!(h.call("import.current", json!({})).is_null());
    });
}

/// The app's own binary, which `cargo test` builds for the tests of `tests/`. Where cargo puts the unit test binary differs
/// (`<profile>/deps/`, or deeper in `<profile>/build/<package>/<hash>/out/`), so the target folder is found (the first folder
/// above the test binary with a `CACHEDIR.TAG`) and the binary is taken from `<target>/<profile>/`, `<profile>` being the
/// first folder of the test binary's path inside the target folder.
fn app_binary() -> PathBuf {
    let name = format!("finora{}", std::env::consts::EXE_SUFFIX);
    let test_exe = std::env::current_exe().unwrap();
    let target = test_exe.ancestors().skip(1).find(|dir| dir.join("CACHEDIR.TAG").is_file());
    let target = target.unwrap_or_else(|| panic!("no cargo target folder (CACHEDIR.TAG) above {}", test_exe.display()));
    let profile = test_exe.strip_prefix(target).ok().and_then(|rel| rel.components().next());
    let exe = profile.map(|p| target.join(p).join(&name)).filter(|p| p.is_file());
    exe.unwrap_or_else(|| panic!("{name} is not built in {}: run `cargo test -p finora`", target.display()))
}

/// The three-page statement of the reader's tests (invented): four rows, balances 1,000.00 and 2,912.00, account BE68 5390 0754 7034.
fn statement_pdf() -> Vec<u8> {
    use kb_pdf_support::*;
    make_pdf(&statement_pages(), &Opts::default())
}

#[path = "../../../../../crates/kb-pdf/tests/support/mod.rs"]
mod kb_pdf_support;

#[test]
fn a_pdf_statement_is_chosen_read_and_reviewed_like_a_csv_file() {
    crate::testkit::run(|| {
        let h = Harness::with_reader("light", "en", Some(app_binary()));
        h.open();
        let state = h.state();
        assert!(!state.get_reading());
        h.offer("statement.pdf", &statement_pdf());
        state.invoke_choose_pdf_clicked();
        hook::pump();
        // The review is the CSV one: the rows, the PDF badge, the balances that add up, and the commit.
        assert_eq!(state.get_view(), "review");
        assert!(!state.get_busy() && !state.get_reading());
        assert_eq!(h.rows(), 4);
        assert!(state.get_subtitle().contains("PDF"), "{}", state.get_subtitle());
        assert_eq!(state.get_banner(), "The amounts add up to the closing balance on the statement.");
        assert!(!state.get_banner_warn());
        assert!(state.get_can_commit());
        state.invoke_commit_clicked();
        hook::pump();
        assert_eq!(h.transactions()["total"], 4);
        assert_eq!(state.get_view(), "start");
    });
}

#[test]
fn a_pdf_chosen_with_the_file_button_is_read_as_a_pdf_too() {
    crate::testkit::run(|| {
        let h = Harness::with_reader("light", "en", Some(app_binary()));
        h.open();
        h.choose("statement.pdf", &statement_pdf());
        assert_eq!(h.state().get_view(), "review");
        assert_eq!(h.rows(), 4);
    });
}

#[test]
fn a_pdf_without_a_table_says_so_and_does_not_ask_for_columns() {
    crate::testkit::run(|| {
        use kb_pdf_support::*;
        let h = Harness::with_reader("light", "en", Some(app_binary()));
        h.open();
        let page = PageSpec {
            texts: vec![t(40.0, 700.0, "Dear customer, this letter has no table of transactions in it.")],
            ..PageSpec::default()
        };
        h.choose("letter.pdf", &make_pdf(&[page], &Opts::default()));
        let state = h.state();
        assert_eq!(state.get_view(), "review");
        assert_eq!(state.get_map_instance().row_count(), 0, "no columns to choose in a PDF without a table");
        assert!(!state.get_can_commit());
        let notes: Vec<String> = state.get_notes().iter().map(|n| n.to_string()).collect();
        assert!(notes.iter().any(|n| n.starts_with("Finora couldn’t find the transactions table")), "{notes:?}");
        assert!(notes.iter().any(|n| n.starts_with("No table was found. Pages read: 1")), "{notes:?}");
    });
}

#[test]
fn the_page_shows_the_progress_of_the_read_and_cancel_is_the_persons_own_choice() {
    crate::testkit::run(|| {
        let h = Harness::new("light", "en");
        h.open();
        let state = h.state();
        // Progress before a read has started is not shown.
        with_page(|p| p.pdf_progress(1, 3));
        assert!(!state.get_reading());
        with_page(|p| p.reading_started());
        assert!(state.get_reading());
        assert_eq!(state.get_reading_text(), "Reading the PDF…");
        with_page(|p| p.pdf_progress(2, 3));
        assert_eq!(state.get_reading_text(), "Reading the PDF… page 2 of 3");
        // Cancel asks the service, which has no read to stop: nothing is wrong.
        state.invoke_pdf_cancel_clicked();
        hook::pump();
        // A cancelled read ends quietly at the start; the text and the busy state are gone.
        state.set_busy(true);
        with_page(|p| p.opened(Opened::Analysed(Err(kb_service::AppError::new("import.pdf_cancelled", "Reading the PDF was cancelled.")))));
        assert!(!state.get_reading() && !state.get_busy());
        assert_eq!(state.get_view(), "start");
    });
}

#[test]
fn the_kind_of_a_file_comes_from_its_first_bytes() {
    crate::testkit::run(|| {
        assert_eq!(file_kind(b"%PDF-1.7"), "pdf");
        assert_eq!(file_kind(b"  \n<?xml version"), "xml");
        assert_eq!(file_kind(b"\xef\xbb\xbf<Document>"), "xml");
        assert_eq!(file_kind(b"\xff\xfe<\0?\0"), "xml");
        assert_eq!(file_kind(b"<\0?\0x\0"), "xml");
        assert_eq!(file_kind(b"\0<\0?"), "xml");
        assert_eq!(file_kind(b"Date;Amount"), "csv");
        assert_eq!(file_kind(b""), "csv");
    });
}

#[test]
fn base64_matches_the_standard_alphabet() {
    crate::testkit::run(|| {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"a"), "YQ==");
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64(b"hello world"), "aGVsbG8gd29ybGQ=");
        assert_eq!(base64(&[0xfb, 0xff, 0xbf]), "+/+/");
    });
}

#[test]
fn the_fixture_answers_what_the_page_reads() {
    crate::testkit::run(|| {
        use kb_service::{FixtureConfig, FixtureService};
        let config = FixtureConfig { state: "unlocked".into(), ..FixtureConfig::default() };
        let service = FixtureService::from_json(include_str!("../../../fixtures/pages/import.json"), config).expect("fixture");
        let batches = parse_batches(&block_on(service.invoke("import.batches", json!({}))).expect("batches"));
        assert_eq!((batches.len(), batches[0].remaining, batches[1].remaining), (2, 42, 0));
        assert!(block_on(service.invoke("import.current", json!({}))).expect("current").is_null());
    });
}

const CLEAN: &str = "Date;Amount;Description;Counterparty\n\
03/10/2026;-12,50;BAKERY;Bakery\n\
05/10/2026;2500,00;SALARY OCTOBER;Employer\n\
09/10/2026;-45,10;GROCERIES;Supermarket\n";

const LATER: &str = "Date;Amount;Description;Counterparty\n12/10/2026;-3,00;TEA;Cafe\n";

/// Draws frames so that the components behind `if` exist and their `init` has run.
fn draw(h: &Harness) {
    shot::open(&h.window, &h.ui, 1440, 900, 1.0);
    hook::pump();
    for _ in 0..3 {
        drop(shot::pixels(&h.window));
    }
}

/// No account is left to import into: the ones of the seeded database are archived.
fn archive_all(h: &Harness) {
    for a in h.call("accounts.list", json!({})).as_array().unwrap() {
        h.call("accounts.update", json!({ "id": a["id"], "archived": true }));
    }
}

#[test]
fn the_top_bar_button_opens_the_import_page() {
    crate::testkit::run(|| {
        let h = Harness::new("light", "en");
        crate::pages::show(&h.ctl, &h.ui, "transactions");
        h.ui.global::<ShellState>().set_page("transactions".into());
        h.ui.set_screen("shell".into());
        hook::pump();
        // The top bar's Import button goes through the shell's `go`.
        h.ui.global::<ShellState>().invoke_go("import".into());
        hook::pump();
        assert_eq!(h.ui.global::<ShellState>().get_page(), "import");
        assert_eq!(h.state().get_view(), "start");
    });
}

#[test]
fn adding_the_first_account_from_the_page_selects_it_and_shows_the_drop_zone() {
    crate::testkit::run(|| {
        let h = Harness::new("light", "en");
        archive_all(&h);
        h.open();
        let state = h.state();
        assert!(state.get_loaded() && !state.get_has_accounts());

        state.invoke_add_account_clicked();
        hook::pump();
        let form = h.ui.global::<AccountFormState>();
        assert!(form.get_dialog_open() && form.get_is_new());
        assert_eq!(form.get_intro(), "Transactions belong to an account. Add that account first.");
        form.set_name("Brand new".into());
        form.invoke_form_edited();
        form.invoke_save();
        hook::pump();

        assert!(!form.get_dialog_open());
        assert!(state.get_has_accounts());
        draw(&h);
        assert!(state.get_choose_focused(), "the file button has the focus the card's button had");
        assert!(!state.get_focus_choose());
        let id = h.call("accounts.list", json!({})).as_array().unwrap().iter().find(|a| a["name"] == "Brand new").unwrap()["id"].as_i64();
        let shown = state.get_accounts();
        assert_eq!(shown.row_count(), 1);
        assert_eq!(shown.row_data(state.get_account_index() as usize).unwrap(), "Brand new");
        assert!(id.is_some());
    });
}

#[test]
fn the_first_import_says_the_overview_is_ready_and_the_second_does_not() {
    crate::testkit::run(|| {
        let h = Harness::new("light", "en");
        h.open();
        let state = h.state();
        h.choose("october.csv", CLEAN.as_bytes());
        assert_eq!(state.get_view(), "review");
        state.invoke_commit_clicked();
        hook::pump();
        assert!(state.get_done_visible() && state.get_done_first());
        assert_eq!(state.get_done_title(), "Your overview is ready");
        assert_eq!(state.get_done_body(), "3 transactions from Everyday account are in. Here\u{2019}s your month.");
        assert_eq!(h.call("prefs.get", json!({}))["firstTipDone"], false);
        draw(&h);
        assert!(state.get_done_show_focused(), "Show my overview has the focus");

        // Show my overview goes to the month of the last transaction.
        state.invoke_done_show();
        assert_eq!(h.ui.global::<ShellState>().get_page(), "overview");
        assert_eq!(h.ctl.shown_month(), (2026, 10));

        h.open();
        h.choose("later.csv", LATER.as_bytes());
        state.invoke_commit_clicked();
        hook::pump();
        assert!(state.get_done_visible() && !state.get_done_first());
        assert!(state.get_done_text().contains("1 transaction imported"), "{}", state.get_done_text());
    });
}

#[test]
fn only_a_first_import_that_brings_something_in_is_the_ready_moment() {
    assert!(ready_moment(true, 3));
    assert!(!ready_moment(true, 0), "nothing came in");
    assert!(!ready_moment(false, 3), "not the first");
}

#[test]
fn the_ready_card_does_not_take_the_focus_from_an_open_dialog() {
    crate::testkit::run(|| {
        let h = Harness::new("light", "en");
        h.open();
        let state = h.state();
        h.choose("october.csv", CLEAN.as_bytes());
        state.invoke_commit_clicked();
        state.set_undo_open(true);
        hook::pump();
        draw(&h);
        assert!(state.get_done_first() && !state.get_done_show_focused());
    });
}

#[test]
fn select_account_picks_the_account_in_the_list() {
    crate::testkit::run(|| {
        let h = Harness::new("light", "en");
        h.open();
        let state = h.state();
        assert_eq!(state.get_account_index(), 0);
        let last = h.call("accounts.list", json!({})).as_array().unwrap().last().unwrap()["id"].as_i64().unwrap();
        select_account(last);
        hook::pump();
        assert_eq!(state.get_account_index(), state.get_accounts().row_count() as i32 - 1);
    });
}

/// The "Your overview is ready" card (`P4_SHOTS`, `P4_THEME`, `P4_LANG`).
#[test]
#[ignore = "writes screenshots: needs P4_SHOTS"]
fn ready_screenshot() {
    crate::testkit::run(|| {
        let (Ok(dir), theme, lang) = (
            std::env::var("P4_SHOTS"),
            std::env::var("P4_THEME").unwrap_or("light".into()),
            std::env::var("P4_LANG").unwrap_or("en".into()),
        ) else {
            return;
        };
        let h = Harness::new(&theme, &lang);
        h.open();
        h.choose("october.csv", CLEAN.as_bytes());
        h.state().invoke_commit_clicked();
        hook::pump();
        shot::open(&h.window, &h.ui, 1440, 900, 1.0);
        hook::pump();
        slint::platform::update_timers_and_animations();
        shot::write_png(&h.window, &PathBuf::from(dir).join(format!("import-ready-{theme}-{lang}.png")));
    });
}

/// The page in its states (`P4_SHOTS`, `P4_THEME`, `P4_LANG`).
#[test]
#[ignore = "writes screenshots: needs P4_SHOTS"]
fn screenshots() {
    crate::testkit::run(|| {
        let (Ok(dir), theme, lang) = (
            std::env::var("P4_SHOTS"),
            std::env::var("P4_THEME").unwrap_or("light".into()),
            std::env::var("P4_LANG").unwrap_or("en".into()),
        ) else {
            return;
        };
        let h = Harness::new(&theme, &lang);
        let out = |name: &str| PathBuf::from(&dir).join(format!("{name}-{theme}-{lang}.png"));
        let snap = |name: &str| {
            hook::pump();
            slint::platform::update_timers_and_animations();
            shot::write_png(&h.window, &out(name));
        };
        let mut csv = String::from("Date;Amount;Description;Counterparty;Account\n");
        for (i, (who, desc, cents)) in [
            ("Delhaize", "CARD PAYMENT DELHAIZE 4411", "-42,50"),
            ("Landlord", "STANDING ORDER RENT", "-850,00"),
            ("Employer", "SALARY NOVEMBER", "2850,00"),
            ("Cafe Central", "COFFEE", "-4,20"),
            ("Proximus", "INVOICE 2026-11", "-54,90"),
            ("Bakery", "BREAD", "-18,99"),
        ]
        .iter()
        .cycle()
        .take(30)
        .enumerate()
        {
            csv.push_str(&format!("{:02}/11/2026;{cents};{desc};{who};BE71096123456769\n", 14 - i / 3));
        }
        csv.push_str("31/13/2026;-8,00;UNKNOWN DATE;Cafe;\n01/11/2026;abc;UNKNOWN AMOUNT;Cafe;\n");
        h.call("transactions.create", json!({ "accountId": 1, "bookingDate": "2026-11-13", "amountCents": -4250, "description": "CARD PAYMENT DELHAIZE 4411", "counterpartyName": "Delhaize" }));
        h.call("categories.create", json!({ "name": "Groceries (import)", "kind": "expense" }));
        h.open();
        shot::open(&h.window, &h.ui, 1440, 900, 1.0);
        h.choose("older.csv", b"Date;Amount;Description\n02/11/2026;-5,00;OLD\n");
        h.state().invoke_commit_clicked();
        hook::pump();
        snap("start");
        h.choose("november.csv", csv.as_bytes());
        snap("review-problems");
        h.state().invoke_filter_picked(0);
        h.state().set_cursor(0);
        h.state().invoke_cursor_changed(0);
        snap("review-all");
        h.state().invoke_filter_picked(h.state().get_filters().row_count() as i32 - 2);
        h.state().invoke_activated(0);
        snap("row-dialog");
        h.state().invoke_row_close();
        h.state().invoke_columns_clicked();
        snap("columns");
        h.state().invoke_map_close();
        h.state().invoke_filter_picked(0);
        h.state().invoke_commit_clicked();
        hook::pump();
        snap("done");
        h.state().invoke_batch_undo(0);
        snap("undo");
        // The page of a database without accounts (the top bar shows Import as the current page).
        let empty = Harness::new(&theme, &lang);
        archive_all(&empty);
        empty.open();
        shot::open(&empty.window, &empty.ui, 1440, 900, 1.0);
        hook::pump();
        slint::platform::update_timers_and_animations();
        shot::write_png(&empty.window, &out("no-account"));
    });
}
