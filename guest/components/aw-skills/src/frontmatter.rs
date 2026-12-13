//! Reading `SKILL.md`: the YAML frontmatter between the first two `---`
//! lines, then the Markdown body.
//!
//! Validation is lenient, as the Agent Skills client guide recommends:
//! cosmetic problems (a name that does not match its directory, a long
//! name, an unknown field) are warnings and the skill still loads; a skill
//! without a description, or whose frontmatter cannot be read at all, is
//! skipped.

use std::collections::BTreeMap;

use yaml_rust2::{Yaml, YamlLoader};

/// The most characters a name may have.
pub const MAX_NAME: usize = 64;
/// The most characters a description may have.
pub const MAX_DESCRIPTION: usize = 1024;
/// The most characters `compatibility` may have.
pub const MAX_COMPATIBILITY: usize = 500;

/// The frontmatter fields the specification defines.
const FIELDS: [&str; 6] = [
    "name",
    "description",
    "license",
    "compatibility",
    "metadata",
    "allowed-tools",
];

/// What one `SKILL.md` says about its skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frontmatter {
    /// The skill's name: the frontmatter's, else its directory's.
    pub name: String,
    /// What the skill does and when to use it.
    pub description: String,
    /// The tools the skill pre-approves, as written, space-separated.
    pub allowed_tools: Vec<String>,
    /// `metadata`, string to string.
    pub metadata: BTreeMap<String, String>,
}

/// A parsed `SKILL.md`, with what was wrong in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    /// The skill, or `None` when it cannot be used.
    pub skill: Option<Frontmatter>,
    /// The body after the frontmatter, trimmed.
    pub body: String,
    /// Problems, in the order found. When `skill` is `None` the last one
    /// says why it was skipped.
    pub problems: Vec<String>,
}

/// Parses `text`, the content of `<dir>/SKILL.md`.
pub fn parse(text: &str, dir: &str) -> Parsed {
    let mut problems = Vec::new();
    let Some((yaml, body)) = split(text) else {
        problems.push("it has no frontmatter: it must start with a `---` line and close it with another".to_string());
        return Parsed {
            skill: None,
            body: String::new(),
            problems,
        };
    };
    let body = body.trim().to_string();
    let doc = match load(yaml) {
        Ok(doc) => doc,
        Err(error) => {
            problems.push(format!("its frontmatter is not YAML: {error}"));
            return Parsed {
                skill: None,
                body,
                problems,
            };
        }
    };
    let Yaml::Hash(map) = doc else {
        problems.push("its frontmatter is not a set of `key: value` lines".to_string());
        return Parsed {
            skill: None,
            body,
            problems,
        };
    };
    for key in map.keys() {
        match key.as_str() {
            Some(key) if FIELDS.contains(&key) => {}
            Some(key) => problems.push(format!("unknown field `{key}`")),
            None => problems.push("a field name is not text".to_string()),
        }
    }
    let field = |name: &str| map.get(&Yaml::String(name.to_string()));

    let description = text_of(field("description")).unwrap_or_default();
    if description.trim().is_empty() {
        problems.push("it has no description, which the model needs to choose it".to_string());
        return Parsed {
            skill: None,
            body,
            problems,
        };
    }
    if description.chars().count() > MAX_DESCRIPTION {
        problems.push(format!("its description is longer than {MAX_DESCRIPTION} characters"));
    }

    let name = match text_of(field("name")) {
        Some(name) if !name.trim().is_empty() => name.trim().to_string(),
        _ => {
            problems.push(format!("it has no name; using its directory's, `{dir}`"));
            dir.to_string()
        }
    };
    if name != dir {
        problems.push(format!("its name `{name}` does not match its directory `{dir}`"));
    }
    if let Some(problem) = name_problem(&name) {
        problems.push(problem);
    }
    if let Some(compatibility) = text_of(field("compatibility"))
        && compatibility.chars().count() > MAX_COMPATIBILITY
    {
        problems.push(format!(
            "its compatibility is longer than {MAX_COMPATIBILITY} characters"
        ));
    }
    let mut metadata = BTreeMap::new();
    match field("metadata") {
        None | Some(Yaml::Null) => {}
        Some(Yaml::Hash(entries)) => {
            for (key, value) in entries {
                match (text_of(Some(key)), text_of(Some(value))) {
                    (Some(key), Some(value)) => {
                        metadata.insert(key, value);
                    }
                    _ => problems.push("a metadata entry is not text to text".to_string()),
                }
            }
        }
        Some(_) => problems.push("its metadata is not a map of text to text".to_string()),
    }
    let allowed_tools = match field("allowed-tools") {
        None | Some(Yaml::Null) => Vec::new(),
        Some(Yaml::Array(items)) => items.iter().filter_map(|item| text_of(Some(item))).collect(),
        other => text_of(other)
            .map(|tools| tools.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default(),
    };
    Parsed {
        skill: Some(Frontmatter {
            name,
            description: description.trim().to_string(),
            allowed_tools,
            metadata,
        }),
        body,
        problems,
    }
}

/// What is wrong with `name` by the specification's rules, if anything.
pub fn name_problem(name: &str) -> Option<String> {
    if name.chars().count() > MAX_NAME {
        return Some(format!("its name is longer than {MAX_NAME} characters"));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return Some(format!(
            "its name `{name}` has characters other than lowercase letters, digits and `-`"
        ));
    }
    if name.starts_with('-') || name.ends_with('-') || name.contains("--") {
        return Some(format!("its name `{name}` starts or ends with `-`, or has `--`"));
    }
    None
}

/// The frontmatter and the rest, when `text` starts with a `---` line that
/// a later `---` line closes.
fn split(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let rest = text.strip_prefix("---")?;
    let rest = rest.strip_prefix("\r\n").or_else(|| rest.strip_prefix('\n'))?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return Some((&rest[..offset], &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

/// The YAML document of `yaml`, retried with unquoted values that hold
/// `: ` quoted, which YAML refuses but many clients accept.
fn load(yaml: &str) -> Result<Yaml, String> {
    match first_doc(yaml) {
        Ok(doc) => Ok(doc),
        Err(error) => {
            let quoted = quote_colons(yaml);
            if quoted == yaml {
                return Err(error);
            }
            first_doc(&quoted).map_err(|_| error)
        }
    }
}

fn first_doc(yaml: &str) -> Result<Yaml, String> {
    let docs = YamlLoader::load_from_str(yaml).map_err(|error| error.to_string())?;
    Ok(docs.into_iter().next().unwrap_or(Yaml::Null))
}

/// `yaml` with each top-level `key: value` whose plain value holds `: `
/// written as a single-quoted string.
fn quote_colons(yaml: &str) -> String {
    yaml.lines()
        .map(|line| {
            let Some((key, value)) = line.split_once(": ") else {
                return line.to_string();
            };
            let plain_key = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            let value = value.trim();
            let plain_value = !value.starts_with(['"', '\'', '|', '>', '[', '{', '&', '*', '!']);
            if plain_key && plain_value && value.contains(": ") {
                format!("{key}: '{}'", value.replace('\'', "''"))
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A scalar as text: strings as they are, numbers and booleans as written.
fn text_of(value: Option<&Yaml>) -> Option<String> {
    match value? {
        Yaml::String(text) | Yaml::Real(text) => Some(text.clone()),
        Yaml::Integer(number) => Some(number.to_string()),
        Yaml::Boolean(flag) => Some(flag.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(text: &str, dir: &str) -> Parsed {
        parse(text, dir)
    }

    #[test]
    fn a_minimal_skill_parses() {
        let parsed = skill(
            "---\nname: pdf\ndescription: Works with PDFs.\n---\n\n# PDF\nSteps.\n",
            "pdf",
        );
        assert_eq!(parsed.problems, Vec::<String>::new());
        let found = parsed.skill.unwrap();
        assert_eq!(found.name, "pdf");
        assert_eq!(found.description, "Works with PDFs.");
        assert_eq!(parsed.body, "# PDF\nSteps.");
    }

    #[test]
    fn optional_fields_are_read() {
        let parsed = skill(
            "---\nname: pdf\ndescription: d\nlicense: Apache-2.0\ncompatibility: needs git\nmetadata:\n  author: me\n  version: \"1.0\"\nallowed-tools: Bash(git:*) Read\n---\nbody",
            "pdf",
        );
        assert_eq!(parsed.problems, Vec::<String>::new());
        let found = parsed.skill.unwrap();
        assert_eq!(found.allowed_tools, ["Bash(git:*)", "Read"]);
        assert_eq!(found.metadata.get("version").map(String::as_str), Some("1.0"));
    }

    #[test]
    fn cosmetic_problems_warn_and_load() {
        let parsed = skill("---\nname: PDF--x\ndescription: d\nsurprise: yes\n---\n", "pdf");
        assert!(parsed.skill.is_some());
        assert!(
            parsed.problems.iter().any(|p| p.contains("unknown field `surprise`")),
            "{:?}",
            parsed.problems
        );
        assert!(
            parsed
                .problems
                .iter()
                .any(|p| p.contains("does not match its directory"))
        );
        assert!(parsed.problems.iter().any(|p| p.contains("characters other than")));
    }

    #[test]
    fn a_long_name_and_description_warn() {
        let name = "a".repeat(65);
        let text = format!("---\nname: {name}\ndescription: {}\n---\n", "d".repeat(1025));
        let parsed = skill(&text, &name);
        assert!(parsed.skill.is_some());
        assert!(parsed.problems.iter().any(|p| p.contains("longer than 64")));
        assert!(parsed.problems.iter().any(|p| p.contains("longer than 1024")));
    }

    #[test]
    fn a_missing_name_uses_the_directory() {
        let parsed = skill("---\ndescription: d\n---\n", "notes");
        assert_eq!(parsed.skill.unwrap().name, "notes");
        assert!(parsed.problems[0].contains("has no name"));
    }

    #[test]
    fn a_missing_description_skips_the_skill() {
        let parsed = skill("---\nname: pdf\n---\nbody", "pdf");
        assert_eq!(parsed.skill, None);
        assert!(parsed.problems.last().unwrap().contains("no description"));
        let parsed = skill("---\nname: pdf\ndescription: \"  \"\n---\n", "pdf");
        assert_eq!(parsed.skill, None);
    }

    #[test]
    fn missing_or_unclosed_frontmatter_skips_the_skill() {
        assert_eq!(skill("# just markdown", "x").skill, None);
        assert_eq!(skill("---\nname: x\ndescription: d\n", "x").skill, None);
    }

    #[test]
    fn unquoted_colons_are_accepted() {
        let parsed = skill(
            "---\nname: pdf\ndescription: Use this skill when: the user asks about PDFs\n---\n",
            "pdf",
        );
        assert_eq!(
            parsed.skill.unwrap().description,
            "Use this skill when: the user asks about PDFs"
        );
    }

    #[test]
    fn broken_yaml_skips_the_skill() {
        let parsed = skill("---\nname: [unclosed\ndescription: d\n---\n", "x");
        assert_eq!(parsed.skill, None);
        assert!(parsed.problems[0].contains("not YAML"));
    }

    #[test]
    fn windows_line_endings_and_a_bom_parse() {
        let parsed = skill("\u{feff}---\r\nname: pdf\r\ndescription: d\r\n---\r\nbody\r\n", "pdf");
        assert_eq!(parsed.skill.unwrap().name, "pdf");
        assert_eq!(parsed.body, "body");
    }
}
