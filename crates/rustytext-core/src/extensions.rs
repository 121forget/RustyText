//! Third-party packages are data only: they can recognize and transform text.
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use std::collections::BTreeSet;

pub const CASE_PREFIX: &str = "ext-case:";
pub const ACTION_PREFIX: &str = "ext-action:";
pub const MAX_PACKAGE: usize = 64 * 1024;
const MAX_TEXT: usize = 64 * 1024;

fn valid_id(id: &str) -> bool {
    (1..=48).contains(&id.len())
        && id.as_bytes()[0].is_ascii_lowercase()
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn reference(value: &str, prefix: &str) -> bool {
    value
        .strip_prefix(prefix)
        .and_then(|s| s.split_once('/'))
        .is_some_and(|(package, item)| valid_id(package) && valid_id(item))
}

pub fn is_case(value: &str) -> bool {
    reference(value, CASE_PREFIX)
}
pub fn is_action(value: &str) -> bool {
    reference(value, ACTION_PREFIX)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Manifest {
    format: String,
    schema_version: u32,
    id: String,
    name: String,
    version: String,
    #[serde(default)]
    recognitions: Vec<Recognition>,
    #[serde(default)]
    actions: Vec<Action>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recognition {
    id: String,
    name: String,
    pattern: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Action {
    id: String,
    name: String,
    pattern: String,
    replacement: String,
}

pub struct Package {
    pub id: String,
    pub name: String,
    pub version: String,
    pub recognitions: Vec<Item>,
    pub actions: Vec<Item>,
}

pub struct Item {
    pub key: String,
    pub name: String,
    regex: Regex,
    replacement: String,
}

impl Item {
    pub fn matches(&self, text: &str) -> bool {
        !text.is_empty() && text.len() <= MAX_TEXT && self.regex.is_match(text)
    }

    // Literal replacement; neither expressions nor commands can be evaluated.
    pub fn transform(&self, text: &str) -> Option<String> {
        if text.len() > MAX_TEXT {
            return None;
        }
        let mut output = String::new();
        let mut end = 0;
        for found in self.regex.find_iter(text) {
            let before = &text[end..found.start()];
            if output.len() + before.len() + self.replacement.len() > MAX_TEXT {
                return None;
            }
            output.push_str(before);
            output.push_str(&self.replacement);
            end = found.end();
        }
        if output.len() + text.len() - end > MAX_TEXT {
            return None;
        }
        output.push_str(&text[end..]);
        Some(output)
    }
}

fn valid_label(label: &str) -> bool {
    !label.trim().is_empty() && label.chars().count() <= 80 && !label.chars().any(char::is_control)
}

pub fn parse(bytes: &[u8]) -> Result<Package, String> {
    if bytes.len() > MAX_PACKAGE {
        return Err("扩展包超过 64 KiB".into());
    }
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let m: Manifest =
        serde_json::from_slice(bytes).map_err(|err| format!("扩展包格式无效：{err}"))?;
    if m.format != "rustytext-extension" || m.schema_version != 1 {
        return Err("不支持此第三方扩展格式或版本".into());
    }
    if !valid_id(&m.id)
        || m.id == "editor-jump"
        || !valid_label(&m.name)
        || !valid_label(&m.version)
        || m.recognitions.len() > 8
        || m.actions.len() > 8
        || m.recognitions.is_empty() && m.actions.is_empty()
    {
        return Err("扩展标识、名称、版本或条目数量无效".into());
    }
    let item = |prefix: &str,
                seen: &mut BTreeSet<String>,
                id: String,
                name: String,
                pattern: String,
                replacement: String| {
        if !valid_id(&id)
            || !seen.insert(id.clone())
            || !valid_label(&name)
            || pattern.is_empty()
            || pattern.len() > 1024
            || replacement.len() > 1024
        {
            return Err("扩展条目标识重复或字段无效".into());
        }
        let regex = RegexBuilder::new(&pattern)
            .size_limit(128 * 1024)
            .dfa_size_limit(128 * 1024)
            .build()
            .map_err(|err| format!("扩展正则无效：{err}"))?;
        Ok(Item {
            key: format!("{prefix}{}/{id}", m.id),
            name,
            regex,
            replacement,
        })
    };
    let mut seen = BTreeSet::new();
    let recognitions = m
        .recognitions
        .into_iter()
        .map(|r| {
            item(
                CASE_PREFIX,
                &mut seen,
                r.id,
                r.name,
                r.pattern,
                String::new(),
            )
        })
        .collect::<Result<Vec<_>, String>>()?;
    seen.clear();
    let actions = m
        .actions
        .into_iter()
        .map(|a| {
            item(
                ACTION_PREFIX,
                &mut seen,
                a.id,
                a.name,
                a.pattern,
                a.replacement,
            )
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(Package {
        id: m.id,
        name: m.name,
        version: m.version,
        recognitions,
        actions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const SAMPLE: &[u8] = br##"{"format":"rustytext-extension","schemaVersion":1,"id":"demo","name":"Demo","version":"1.0.0","recognitions":[{"id":"code","name":"Code","pattern":"#[0-9]+"}],"actions":[{"id":"clean","name":"Clean","pattern":"#","replacement":"$1"}]}"##;

    #[test]
    fn extension_recognizes_and_transforms_without_expanding_replacement() {
        let pkg = parse(SAMPLE).unwrap();
        assert!(is_case(&pkg.recognitions[0].key));
        assert!(pkg.recognitions[0].matches("item #123"));
        assert!(!pkg.recognitions[0].matches("item #abc"));
        assert!(is_action(&pkg.actions[0].key));
        assert_eq!(pkg.actions[0].transform("#123").as_deref(), Some("$1123"));
        assert!(pkg.actions[0].transform(&"#".repeat(MAX_TEXT)).is_none());
    }

    #[test]
    fn extension_rejects_unknown_fields_duplicate_ids_and_path_like_ids() {
        let mut manifest: serde_json::Value = serde_json::from_slice(SAMPLE).unwrap();
        manifest["command"] = "anything".into();
        assert!(parse(&serde_json::to_vec(&manifest).unwrap()).is_err());
        manifest.as_object_mut().unwrap().remove("command");
        let actions = manifest["actions"].as_array_mut().unwrap();
        actions.push(actions[0].clone());
        assert!(parse(&serde_json::to_vec(&manifest).unwrap()).is_err());
        assert!(!is_action("ext-action:demo/../x"));
    }
}
