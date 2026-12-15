//! Only the team selected when building Meldow may authorize signed Mac operations.

pub(crate) fn configured() -> Option<&'static str> {
    validate(option_env!("MELDOW_APPLE_TEAM_ID"))
}

fn validate(team: Option<&str>) -> Option<&str> {
    team.filter(|id| {
        id.len() == 10 && *id != "893V37X2CW" && id.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_use_a_configured_meldow_team() {
        for value in [
            None,
            Some(""),
            Some("893V37X2CW"),
            Some("abcd123456"),
            Some("ABCDEF\"123"),
            Some("123"),
        ] {
            assert_eq!(validate(value), None);
        }
        assert_eq!(validate(Some("ABCDE12345")), Some("ABCDE12345"));
    }
}
