use super::avoid_reserved_stem;

#[test]
fn reserved_device_names_get_a_suffix_case_insensitively() {
    for (input, expected) in [
        ("CON", "CON_"),
        ("nul", "nul_"),
        ("Com1", "Com1_"),
        ("LPT9", "LPT9_"),
        ("COM¹", "COM¹_"),
        ("aux.remix", "aux_.remix"),
        ("PRN ", "PRN_"),
        ("CONOUT$", "CONOUT$_"),
    ] {
        assert_eq!(avoid_reserved_stem(input.to_string()), expected, "{input}");
    }
}

#[test]
fn ordinary_titles_are_untouched() {
    for input in [
        "Console",
        "CON - Artist",
        "COM10",
        "LPT",
        "NULL",
        "空",
        "COMA",
        "con-tact",
    ] {
        assert_eq!(avoid_reserved_stem(input.to_string()), input, "{input}");
    }
}
