use super::{ColorCapability, classify};

fn classify_with(vars: &[(&str, &str)], vt: bool) -> ColorCapability {
    classify(
        |key| {
            vars.iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).to_string())
        },
        || vt,
    )
}

#[test]
fn windows_terminal_is_truecolor_even_without_colorterm() {
    assert_eq!(
        classify_with(&[("WT_SESSION", "1b2c")], false),
        ColorCapability::TrueColor
    );
}

#[test]
fn powershell_on_vt_capable_console_defaults_to_truecolor() {
    assert_eq!(classify_with(&[], true), ColorCapability::TrueColor);
}

#[test]
fn legacy_console_without_vt_does_not_paint_black_rgb() {
    assert_eq!(classify_with(&[], false), ColorCapability::NoColor);
}

#[test]
fn explicit_colorterm_and_embedded_terminals_win() {
    for vars in [
        &[("COLORTERM", "TrueColor")][..],
        &[("TERM_PROGRAM", "vscode")][..],
        &[("ConEmuANSI", "ON")][..],
    ] {
        assert_eq!(classify_with(vars, false), ColorCapability::TrueColor);
    }
    assert_eq!(
        classify_with(&[("ConEmuANSI", "OFF"), ("WT_SESSION", " ")], false),
        ColorCapability::NoColor
    );
}
