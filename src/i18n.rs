//! The language of what the application says: English, or French when chosen. One setting for the whole
//! application, since much of the text (job logs, benchmark steps, advice) is written outside any request.
use std::sync::atomic::{AtomicBool, Ordering};

pub const LANGUAGES: [&str; 2] = ["en", "fr"];
static FRENCH: AtomicBool = AtomicBool::new(false);

/// Sets the language from its code; anything but "fr" is English.
pub fn set(code: &str) {
    FRENCH.store(code.eq_ignore_ascii_case("fr"), Ordering::Relaxed);
}

pub fn french() -> bool {
    FRENCH.load(Ordering::Relaxed)
}

pub fn code() -> &'static str {
    if french() { "fr" } else { "en" }
}

/// The text in the current language.
pub fn pick<'a>(en: &'a str, fr: &'a str) -> &'a str {
    if french() { fr } else { en }
}

/// format! in the current language: tr!("English {x}", "Français {x}", args…) gives a String.
#[macro_export]
macro_rules! tr {
    ($en:literal, $fr:literal $(, $arg:expr)* $(,)?) => {
        if $crate::i18n::french() { format!($fr $(, $arg)*) } else { format!($en $(, $arg)*) }
    };
}

#[cfg(test)]
mod tests {
    #[test]
    fn both_languages() {
        let n = 3;
        super::set("en");
        assert_eq!(
            (
                tr!("{n} packs", "{n} paquets"),
                super::pick("yes", "oui"),
                super::code()
            ),
            ("3 packs".to_string(), "yes", "en")
        );
        super::set("fr");
        assert_eq!(
            (
                tr!("{} packs", "{} paquets", n),
                super::pick("yes", "oui"),
                super::code()
            ),
            ("3 paquets".to_string(), "oui", "fr")
        );
        super::set("en");
    }
}
