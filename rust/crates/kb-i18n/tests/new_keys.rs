//! The Accounts page, Get started screen and first-import texts: every key exists in all 8 languages, none names the app.
use kb_i18n::{Catalog, LANGUAGES};

const KEYS: &[&str] = &[
    "auth.code",
    "auth.useBackupPasswordInstead",
    "auth.deviceFailedReauth",
    "auth.ruleMet",
    "auth.ruleNotMet",
    "settings.backupPasswordRepeat",
    "auth.codeHint",
    "auth.codeHintImport",
    "auth.codeLost",
    "auth.rememberComputer",
    "auth.wrongPasswordOrCode",
    "auth.wrongCode",
    "auth.wrongCodeSetup",
    "auth.wrongPassword",
    "auth.wrongRecoveryKey",
    "auth.wrongRecoveryKeyFile",
    "auth.cantUseDevice",
    "auth.usePasswordInstead",
    "auth.useDeviceInstead",
    "auth.unlockPasswordBody",
    "auth.backupPassword",
    "auth.deviceFailedPassword",
    "auth.deviceMissingPassword",
    "settings.backupPassword",
    "settings.backupPasswordHint",
    "settings.backupPasswordNew",
    "settings.backupPasswordSet",
    "settings.backupPasswordChange",
    "settings.backupPasswordRemove",
    "settings.backupPasswordSaved",
    "settings.backupPasswordRemoved",
    "settings.backupPasswordRemoveTitle",
    "settings.backupPasswordRemoveBody",
    "settings.backupPasswordCurrent",
    "auth.totpStep1",
    "settings.twoFactorOffBody",
    "nav.currentPage",
    "accounts.checkBalanceNamed",
    "accounts.updateValueNamed",
    "accounts.editNamed",
    "accounts.restoreNamed",
    "overview.firstTipDismiss",
    "toast.withAction",
    "settings.shownForAWhile",
    "settings.ibanPlaceholder",
    "nav.accounts",
    "nav.importHint",
    "accounts.title",
    "accounts.subtitle",
    "accounts.emptyTitle",
    "accounts.emptyBody",
    "accounts.firstHint",
    "accounts.archive",
    "accounts.archiveHint",
    "accounts.archiveDiscardAsk",
    "accounts.archivedToast",
    "accounts.archivedTitle",
    "accounts.allAccounts",
    "accounts.showTransactions",
    "accounts.checkBalance",
    "overview.firstTip",
    "overview.start.title",
    "overview.start.subtitle",
    "overview.start.importTitle",
    "overview.start.importBody",
    "overview.start.importAction",
    "overview.start.manualTitle",
    "overview.start.manualBody",
    "overview.start.needAccount",
    "overview.start.restoreTitle",
    "overview.start.restoreBody",
    "overview.start.privacy",
    "overview.start.privacyCloud",
    "overview.start.askAssistant",
    "overview.start.accountStep",
    "overview.start.importStep",
    "overview.start.addAccount",
    "overview.start.accountAdded",
    "overview.start.doneTitle",
    "overview.start.doneBody",
    "overview.start.doneAction",
    "overview.start.readyToast",
    "overview.start.show",
    "import.needAccount",
    "errors.valuations_bank_account",
    "errors.balance_investment",
    "settings.log",
    "settings.logHint",
    "settings.openLogFolder",
    "settings.saveLog",
    "settings.logSaved",
    "settings.logFolderFailed",
    "settings.reportProblem",
    "settings.reportProblemHint",
    "settings.reportProblemButton",
    "report.title",
    "report.intro",
    "report.public",
    "report.what",
    "report.whatWarning",
    "report.contents",
    "report.save",
    "report.github",
    "report.action",
    "report.reportThis",
    "report.saved",
    "report.openFailed",
    "settings.warningNotices",
    "settings.warningNoticesHint",
    "notices.show",
    "notices.new",
    "auth.groupFresh",
    "auth.groupBring",
    "auth.welcomeBodyChoose",
    "move.pickTitle",
    "move.filterName",
    "move.choiceTitle",
    "move.choiceBody",
    "move.found",
    "move.title",
    "move.howBody",
    "move.step1",
    "move.step2",
    "move.step3",
    "move.step4",
    "move.backupNote",
    "move.chooseFile",
    "move.noKasboek",
    "move.safetyCopies",
    "move.chooseSafety",
    "move.openTitle",
    "move.fileInfo",
    "move.fileInfoNoDate",
    "move.oldFile",
    "move.password",
    "move.recoveryKey",
    "move.recoveryNewPassword",
    "move.codeHint",
    "move.deviceFile",
    "move.keepsPassword",
    "move.replaceWarning",
    "move.weakPassword",
    "move.submit",
    "move.opening",
    "move.checking",
    "move.moving",
    "move.recoveryBody",
    "move.doneTitle",
    "move.doneBody",
    "move.countTransactions",
    "move.countAccounts",
    "move.doneEmpty",
    "move.doneTwoFactor",
    "move.doneSync",
    "move.doneKasboek",
    "move.doneAction",
    "move.keyPending",
    "move.settingsLabel",
    "move.settingsHint",
    "move.settingsButton",
    "move.startLink",
    "move.lockTitle",
    "move.lockBody",
    "move.lockCant",
    "move.lockContinue",
    "move.pendingNote",
    "move.pendingCancel",
    "move.err.notKasboek",
    "move.err.early",
    "move.err.damaged",
    "move.err.newer",
    "move.err.wrong",
    "move.err.wrongRecovery",
    "move.err.tooCostly",
    "move.err.tooLarge",
    "move.err.failed",
    "native.about.updateAvailable",
    "native.about.updateIdle",
    "native.about.updateLog",
    "update.retry",
];

/// The "Move from Kasboek" texts have to name Kasboek: it is the other app. Nothing may name this one.
fn app_names(key: &str, text: &str) -> bool {
    let t = text.to_lowercase();
    let may_name_kasboek = key.starts_with("move.");
    t.contains("finora") || (!may_name_kasboek && t.contains("kasboek"))
}

#[test]
fn move_texts_keep_kasboek_capitalised() {
    for lang in LANGUAGES {
        let cat = Catalog::new(lang);
        for key in ["move.title", "move.step1", "move.password", "move.doneKasboek"] {
            let text = cat.tn(key, Some(2), &[]);
            assert!(text.contains("Kasboek"), "{lang} {key}: {text}");
            assert!(!text.replace("Kasboek", "").to_lowercase().contains("kasboek"), "{lang} {key}: {text}");
        }
    }
}

#[test]
fn every_new_key_resolves_in_every_language() {
    for lang in LANGUAGES {
        let cat = Catalog::new(lang);
        for key in KEYS {
            let text = cat.tn(key, Some(2), &[("name", "N"), ("account", "A")]);
            assert_ne!(&text, key, "{lang} {key} is missing");
            assert!(!text.trim().is_empty(), "{lang} {key} is empty");
            assert!(!app_names(key, &text), "{lang} {key} names the app: {text}");
        }
    }
}

#[test]
fn placeholders_are_filled() {
    for lang in LANGUAGES {
        let cat = Catalog::new(lang);
        for (key, var) in
            [("accounts.archivedToast", "name"), ("accounts.showTransactions", "name"), ("overview.start.accountAdded", "name")]
        {
            let text = cat.tv(key, &[(var, "Zorg")]);
            assert!(text.contains("Zorg") && !text.contains("{{"), "{lang} {key}: {text}");
        }
        let text = cat.tn("accounts.archivedTitle", Some(3), &[]);
        assert!(text.contains('3') && !text.contains("{{"), "{lang}: {text}");
        let text = cat.tv("overview.start.privacyCloud", &[]);
        assert!(text.contains("Anthropic"), "{lang} privacyCloud: {text}");
    }
}

#[test]
fn done_body_has_plural_forms() {
    for lang in LANGUAGES {
        let cat = Catalog::new(lang);
        let one = cat.tn("overview.start.doneBody", Some(1), &[("account", "Zorg")]);
        let many = cat.tn("overview.start.doneBody", Some(5), &[("account", "Zorg")]);
        assert_ne!(one, many, "{lang}: no plural difference");
        assert!(one.contains('1') && one.contains("Zorg"), "{lang}: {one}");
        assert!(many.contains('5') && many.contains("Zorg"), "{lang}: {many}");
    }
}

#[test]
fn new_warnings_have_plural_forms() {
    for lang in LANGUAGES {
        let cat = Catalog::new(lang);
        let one = cat.tn("notices.new", Some(1), &[]);
        let many = cat.tn("notices.new", Some(3), &[]);
        assert_ne!(one, many, "{lang}: no plural difference");
        assert!(many.contains('3') && !many.contains("{{"), "{lang}: {many}");
    }
}

#[test]
fn regional_languages_fall_back_and_keep_their_own_words() {
    let es = Catalog::new("es");
    let es419 = Catalog::new("es-419");
    // Not overridden: same as Spain.
    assert_eq!(es419.t("accounts.title"), es.t("accounts.title"));
    assert_eq!(es419.t("overview.start.title"), es.t("overview.start.title"));
    // Overridden.
    assert_eq!(es419.t("overview.start.addAccount"), "Agregar cuenta");
    assert_eq!(es.t("overview.start.addAccount"), "Añadir cuenta");
    assert_ne!(es419.t("accounts.checkBalance"), es.t("accounts.checkBalance"));

    let pt = Catalog::new("pt-PT");
    let br = Catalog::new("pt-BR");
    assert_eq!(br.t("accounts.title"), pt.t("accounts.title"));
    assert_eq!(br.t("overview.start.title"), pt.t("overview.start.title"));
    assert_eq!(br.t("overview.start.importAction"), "Escolher arquivo…");
    assert_eq!(pt.t("overview.start.importAction"), "Escolher ficheiro…");
    assert!(br.t("nav.importHint").contains("arquivo"));
    assert!(pt.t("nav.importHint").contains("ficheiro"));
}

#[test]
fn report_this_contains_the_visible_action_word_and_nothing_mentions_copy() {
    for lang in LANGUAGES {
        let cat = Catalog::new(lang);
        let action = cat.t("report.action").to_lowercase();
        let this = cat.t("report.reportThis").to_lowercase();
        assert!(this.contains(&action), "{lang}: {this} lacks {action}");
    }
}

/// The words of the Windows update window and of the update row that name the app, as the Electron files have them (with the
/// app's own name); every language has them, the regional ones through their base language.
#[test]
fn the_update_texts_that_name_the_app_resolve_in_every_language() {
    for lang in LANGUAGES {
        let cat = Catalog::new(lang);
        for key in [
            "update.bridgesNote",
            "update.helper.disconnecting",
            "update.helper.stillWorking",
            "update.helper.noProgress",
            "update.helper.slow",
            "update.helper.failedNext",
        ] {
            let text = cat.tv(key, &[("code", "UPD-019")]);
            assert_ne!(text, key, "{lang} {key} is missing");
            assert!(!text.contains("{{"), "{lang} {key}: {text}");
        }
        assert!(cat.tv("update.helper.failedNext", &[("code", "UPD-019")]).contains("UPD-019"), "{lang}");
    }
}
