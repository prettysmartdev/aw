//! The text the model reads: the catalogue of skills and the instructions
//! of the active ones.

use std::path::Path;

use crate::discover::Skill;

/// How the model learns to use skills, before the catalogue.
const INSTRUCTIONS: &str = "The following skills provide specialized instructions for specific tasks. \
When a task matches a skill's description, call the skill_activate tool with the skill's name to load its \
full instructions. When a skill refers to files by relative path, they are relative to the skill's \
directory: read them with skill_read, and use absolute paths in other tool calls.";

/// The catalogue block: the instructions, then each skill's name,
/// description and location. Empty when there are no skills.
pub fn catalog(skills: &[Skill]) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let mut text = format!("{INSTRUCTIONS}\n\n<available_skills>\n");
    for skill in skills {
        text.push_str(&format!(
            "  <skill>\n    <name>{}</name>\n    <description>{}</description>\n    <location>{}</location>\n  </skill>\n",
            escape(&skill.front.name),
            escape(&skill.front.description),
            escape(&skill.location.to_string_lossy()),
        ));
    }
    text.push_str("</available_skills>");
    text
}

/// The block of one active skill: its body, cut at `max_bytes`, then its
/// directory and the files in it.
pub fn content(name: &str, dir: &Path, body: &str, max_bytes: usize, files: &[String], cut: bool) -> String {
    let mut text = format!("<skill_content name=\"{}\">\n", escape(name));
    if body.len() > max_bytes {
        let mut end = max_bytes;
        while !body.is_char_boundary(end) {
            end -= 1;
        }
        text.push_str(&body[..end]);
        text.push_str(&format!(
            "\n[the rest of this skill's instructions was cut at {max_bytes} bytes]"
        ));
    } else {
        text.push_str(body);
    }
    text.push_str(&format!(
        "\n\nSkill directory: {}\nRelative paths in this skill are relative to the skill directory.\n",
        dir.display()
    ));
    text.push_str(&resources(files, cut));
    text.push_str("</skill_content>");
    text
}

/// The `<skill_resources>` list, or nothing for a skill with no files.
pub fn resources(files: &[String], cut: bool) -> String {
    if files.is_empty() {
        return String::new();
    }
    let mut text = "<skill_resources>\n".to_string();
    for file in files {
        text.push_str(&format!("  <file>{}</file>\n", escape(file)));
    }
    if cut {
        text.push_str("  <!-- more files not listed -->\n");
    }
    text.push_str("</skill_resources>\n");
    text
}

/// `text` safe inside XML-like tags.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::frontmatter::Frontmatter;

    fn skill(name: &str, description: &str) -> Skill {
        Skill {
            front: Frontmatter {
                name: name.into(),
                description: description.into(),
                allowed_tools: Vec::new(),
                metadata: Default::default(),
            },
            dir: PathBuf::from(format!("/p/skills/{name}")),
            location: PathBuf::from(format!("/p/skills/{name}/SKILL.md")),
        }
    }

    #[test]
    fn no_skills_no_catalog() {
        assert_eq!(catalog(&[]), "");
    }

    #[test]
    fn the_catalog_lists_each_skill_escaped() {
        let text = catalog(&[skill("pdf", "PDFs <and> forms & more")]);
        assert!(text.starts_with("The following skills"));
        assert!(text.contains("<name>pdf</name>"));
        assert!(text.contains("PDFs &lt;and&gt; forms &amp; more"));
        assert!(text.contains("<location>/p/skills/pdf/SKILL.md</location>"));
    }

    #[test]
    fn long_bodies_are_cut_at_a_char_boundary() {
        let text = content("x", Path::new("/d"), "ééé", 3, &[], false);
        assert!(text.contains("é\n[the rest of this skill's instructions was cut at 3 bytes]"));
    }

    #[test]
    fn content_names_the_directory_and_files() {
        let text = content("pdf", Path::new("/d/pdf"), "Do it.", 100, &["a.py".into()], true);
        assert!(text.starts_with("<skill_content name=\"pdf\">\nDo it.\n\nSkill directory: /d/pdf"));
        assert!(text.contains("<file>a.py</file>"));
        assert!(text.contains("more files not listed"));
        assert!(text.ends_with("</skill_content>"));
    }
}
