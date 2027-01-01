//! Which engine runs a pack, and which settings that engine takes, read from the flag table the release ships
//! (data/flags.toml: an entry "models = [...]" names the only engines that accept the flag).

use std::path::Path;

/// The engine of a pack, from the model name its file carries. The longest prefix wins.
pub fn engine_of(file_name: &str) -> Option<&'static str> {
    const TABLE: [(&str, &str); 11] = [
        ("qwen4-35b-a3b", "qwen4exp"),
        ("qwen3.8-flash-next", "qwen4exp"),
        ("qwen3.8-fn", "qwen4exp"),
        ("qwen3.8-27b", "qwen35"),
        ("qwen3.6-35b-a3b", "qwen35moe"),
        ("deepseek", "deepseek41"),
        ("hy4-flash", "hy4flash"),
        ("inkling", "inkling2"),
        ("ernie", "ernie55"),
        ("gemma", "gemma4"),
        ("mistral-5", "mistral5"),
    ];
    let name = file_name.to_ascii_lowercase();
    if name.contains("muse-glimmer") {
        return Some("museglimmer");
    }
    if name.contains("glm") {
        return Some("glm5next");
    }
    TABLE
        .iter()
        .filter(|(mark, _)| name.contains(mark))
        .max_by_key(|(mark, _)| mark.len())
        .map(|(_, e)| *e)
}

pub struct FlagTable(String);

impl FlagTable {
    pub fn load(basalt_dir: &Path) -> Option<Self> {
        std::fs::read_to_string(basalt_dir.join("data").join("flags.toml"))
            .ok()
            .map(FlagTable)
    }

    #[cfg(test)]
    pub fn parse(text: &str) -> Self {
        FlagTable(text.to_string())
    }

    /// Whether the engine takes this setting; None when the table does not know the setting.
    pub fn accepts(&self, key: &str, engine: &str) -> Option<bool> {
        let start = format!("{key}.flag = ");
        let line = self.0.lines().find(|l| l.starts_with(&start))?;
        // "min_models" is another field: look for the field named exactly "models".
        let Some((at, _)) = line
            .match_indices("models = [")
            .find(|(i, _)| *i == 0 || !line[..*i].ends_with('_'))
        else {
            return Some(true); // no list: every engine takes it
        };
        let Some(end) = line[at..].find(']') else {
            return Some(true);
        };
        Some(
            line[at + 10..at + end]
                .split(',')
                .any(|m| m.trim().trim_matches('"') == engine),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn engines_and_flags() {
        assert_eq!(
            engine_of("Mistral-5-Nano-Preview-MXFP4.basalt"),
            Some("mistral5")
        );
        assert_eq!(
            engine_of("Swift-Qwen4-35B-A3B-NVFP4.basalt"),
            Some("qwen4exp")
        );
        assert_eq!(
            engine_of("Muse-Glimmer-1.5-30B-IQ3_S-Basalt-RTX40.basalt"),
            Some("museglimmer")
        );
        assert_eq!(engine_of("unknown.basalt"), None);
        let t = FlagTable(
            "resident-experts.flag = {models = [\"qwen4exp\"]}\nmax-context.flag = {value = \"N\", type = \"i64\"}\nsuffix-draft.flag = {min_models = [\"qwen4exp\"], default = 3, models = [\"qwen4exp\", \"gemma4\"]}\n".into(),
        );
        assert_eq!(t.accepts("resident-experts", "mistral5"), Some(false));
        assert_eq!(t.accepts("resident-experts", "qwen4exp"), Some(true));
        assert_eq!(t.accepts("max-context", "mistral5"), Some(true));
        assert_eq!(t.accepts("suffix-draft", "gemma4"), Some(true));
        assert_eq!(t.accepts("suffix-draft", "mistral5"), Some(false));
        assert_eq!(t.accepts("nonesuch", "gemma4"), None);
    }
}
