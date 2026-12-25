#[derive(Debug, PartialEq, Eq)]
pub(super) enum DialogKey {
    Submit,
    Cancel,
    ConsumeRepeat,
    Other,
}

pub(super) fn dialog_key(key: &str, modified: bool, held: bool) -> DialogKey {
    if modified {
        return DialogKey::Other;
    }
    let action = if key.eq_ignore_ascii_case("enter") || key.eq_ignore_ascii_case("return") {
        DialogKey::Submit
    } else if key.eq_ignore_ascii_case("escape") {
        DialogKey::Cancel
    } else {
        return DialogKey::Other;
    };
    if held {
        DialogKey::ConsumeRepeat
    } else {
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn single_line_dialog_keys_do_not_repeat_or_consume_editing_shortcuts() {
        assert_eq!(dialog_key("enter", false, false), DialogKey::Submit);
        assert_eq!(dialog_key("Escape", false, false), DialogKey::Cancel);
        assert_eq!(dialog_key("enter", false, true), DialogKey::ConsumeRepeat);
        assert_eq!(dialog_key("enter", true, false), DialogKey::Other);
        assert_eq!(dialog_key("a", false, false), DialogKey::Other);
    }
}
