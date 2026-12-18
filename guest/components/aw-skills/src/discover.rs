//! Finding skills: the directories to scan, the skills in them, and which
//! skill a name means when two share it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use crate::frontmatter::{self, Frontmatter};

/// The most skills one hook loads; the rest are reported.
pub const MAX_SKILLS: usize = 500;

/// Directories never scanned for skills.
const SKIPPED: [&str; 2] = [".git", "node_modules"];

/// One skill found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    /// What its frontmatter says.
    pub front: Frontmatter,
    /// Its directory, absolute.
    pub dir: PathBuf,
    /// Its `SKILL.md`, absolute.
    pub location: PathBuf,
}

/// Something wrong with a skill, or a skill left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The `SKILL.md` or directory concerned.
    pub path: PathBuf,
    /// What is wrong.
    pub message: String,
    /// Whether the skill was left out because of it.
    pub skipped: bool,
}

/// The skills of one scan, by name, first found first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    /// The skills, in the order found.
    pub skills: Vec<Skill>,
    /// What was wrong, in the order found.
    pub problems: Vec<Problem>,
}

impl Found {
    /// The skill named `name`.
    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.skills.iter().find(|skill| skill.front.name == name)
    }
}

/// The directories to scan, in precedence order: for each granted
/// directory in grant order, each relative entry of `dirs` under it, then
/// the directory itself; then the absolute entries of `dirs`. Each
/// directory appears once. The directories in or under one of `trusted`
/// come first, in the same order among themselves: a skill the user keeps
/// outside the project is never shadowed by one a repository brings.
pub fn roots(granted: &[String], dirs: &[String], trusted: &[String]) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut push = |path: PathBuf| {
        let path = normalize(&path);
        if !roots.contains(&path) {
            roots.push(path);
        }
    };
    for root in granted {
        let root = Path::new(root);
        for dir in dirs.iter().filter(|dir| !Path::new(dir).is_absolute()) {
            push(root.join(dir));
        }
        push(root.to_path_buf());
    }
    for dir in dirs.iter().filter(|dir| Path::new(dir).is_absolute()) {
        push(PathBuf::from(dir));
    }
    let (mut first, rest): (Vec<PathBuf>, Vec<PathBuf>) = roots.into_iter().partition(|root| is_trusted(root, trusted));
    first.extend(rest);
    first
}

/// Whether `path` is one of the `trusted` directories or inside one. Only
/// an absolute entry counts: a relative one would name a place in every
/// granted directory, the project included.
pub fn is_trusted(path: &Path, trusted: &[String]) -> bool {
    let path = normalize(path);
    trusted
        .iter()
        .map(Path::new)
        .filter(|dir| dir.is_absolute())
        .any(|dir| path.starts_with(normalize(dir)))
}

/// A parsed `SKILL.md`, kept while the file is unchanged.
#[derive(Debug, Clone)]
struct Cached {
    stamp: (Option<SystemTime>, u64),
    parsed: frontmatter::Parsed,
}

/// Scans directories, parsing only `SKILL.md` files that changed since the
/// last scan.
#[derive(Debug, Default)]
pub struct Scanner {
    cache: BTreeMap<PathBuf, Cached>,
}

impl Scanner {
    /// The skills in the skill directories directly under each of `roots`,
    /// and whether any `SKILL.md` was read anew. A root that does not exist
    /// is skipped quietly: the defaults name directories most projects do
    /// not have.
    pub fn scan(&mut self, roots: &[PathBuf]) -> (Found, bool) {
        let mut found = Found::default();
        let mut changed = false;
        let mut seen = Vec::new();
        for root in roots {
            let Ok(entries) = fs::read_dir(root) else {
                continue;
            };
            let mut dirs: Vec<PathBuf> = entries
                .filter_map(|entry| entry.ok())
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .filter(|entry| !SKIPPED.contains(&entry.file_name().to_string_lossy().as_ref()))
                .map(|entry| entry.path())
                .collect();
            dirs.sort();
            for dir in dirs {
                let location = dir.join("SKILL.md");
                let Ok(meta) = fs::metadata(&location) else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                seen.push(location.clone());
                let stamp = (meta.modified().ok(), meta.len());
                let parsed = match self.cache.get(&location) {
                    Some(cached) if cached.stamp == stamp => cached.parsed.clone(),
                    _ => {
                        changed = true;
                        let parsed = match fs::read_to_string(&location) {
                            Ok(text) => frontmatter::parse(&text, &dir_name(&dir)),
                            Err(error) => frontmatter::Parsed {
                                skill: None,
                                body: String::new(),
                                problems: vec![format!("it could not be read: {error}")],
                            },
                        };
                        self.cache.insert(
                            location.clone(),
                            Cached {
                                stamp,
                                parsed: parsed.clone(),
                            },
                        );
                        parsed
                    }
                };
                let skipped = parsed.skill.is_none();
                for (index, message) in parsed.problems.iter().enumerate() {
                    found.problems.push(Problem {
                        path: location.clone(),
                        message: message.clone(),
                        skipped: skipped && index + 1 == parsed.problems.len(),
                    });
                }
                let Some(front) = parsed.skill else {
                    continue;
                };
                if let Some(first) = found.get(&front.name) {
                    found.problems.push(Problem {
                        path: location.clone(),
                        message: format!("`{}` is shadowed by {}", front.name, first.location.display()),
                        skipped: true,
                    });
                    continue;
                }
                if found.skills.len() == MAX_SKILLS {
                    found.problems.push(Problem {
                        path: location.clone(),
                        message: format!("more than {MAX_SKILLS} skills; this one was left out"),
                        skipped: true,
                    });
                    continue;
                }
                found.skills.push(Skill {
                    front,
                    dir: dir.clone(),
                    location,
                });
            }
        }
        let before = self.cache.len();
        self.cache.retain(|path, _| seen.contains(path));
        changed |= self.cache.len() != before;
        (found, changed)
    }
}

/// The body of `skill`'s `SKILL.md`, read now so edits apply at once.
pub fn body(skill: &Skill) -> Result<String, String> {
    let text = fs::read_to_string(&skill.location)
        .map_err(|error| format!("could not read {}: {error}", skill.location.display()))?;
    Ok(frontmatter::parse(&text, &dir_name(&skill.dir)).body)
}

/// Up to `max` files under `dir`, relative and sorted, `SKILL.md` left out,
/// and whether the list was cut.
pub fn resources(dir: &Path, max: usize) -> (Vec<String>, bool) {
    let mut files = Vec::new();
    let mut cut = false;
    walk(dir, dir, 0, max, &mut files, &mut cut);
    files.sort();
    (files, cut)
}

fn walk(base: &Path, dir: &Path, depth: usize, max: usize, files: &mut Vec<String>, cut: &mut bool) {
    if depth > 4 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(|entry| entry.ok()).collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        if SKIPPED.contains(&name.as_str()) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            walk(base, &entry.path(), depth + 1, max, files, cut);
        } else if kind.is_file() {
            let path = entry.path();
            let Ok(relative) = path.strip_prefix(base) else {
                continue;
            };
            if relative == Path::new("SKILL.md") {
                continue;
            }
            if files.len() == max {
                *cut = true;
                return;
            }
            files.push(relative.to_string_lossy().into_owned());
        }
    }
}

/// The file `path` names inside `skill_dir`: relative to it, or absolute
/// inside it. Refuses a path that leaves the directory, or passes through a
/// symbolic link, which could lead out of it.
pub fn inside(skill_dir: &Path, path: &str) -> Result<PathBuf, String> {
    let joined = normalize(&skill_dir.join(path));
    let relative = joined
        .strip_prefix(skill_dir)
        .map_err(|_| format!("{path} is outside the skill's directory, {}", skill_dir.display()))?;
    let mut current = skill_dir.to_path_buf();
    for part in relative.components() {
        current.push(part);
        if fs::symlink_metadata(&current).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Err(format!(
                "{path} passes through a symbolic link, which skill_read does not follow"
            ));
        }
    }
    Ok(joined)
}

/// `path` with `.` and `..` resolved lexically.
pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

fn dir_name(dir: &Path) -> String {
    dir.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A fresh directory under the system's temporary directory.
    pub(crate) fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("aw-skills-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(crate) fn write_skill(root: &Path, dir: &str, name: &str, description: &str) {
        let path = root.join(dir);
        fs::create_dir_all(&path).unwrap();
        fs::write(
            path.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\nBody of {name}.\n"),
        )
        .unwrap();
    }

    #[test]
    fn roots_follow_grant_order_then_dirs() {
        let granted = ["/p".to_string(), "/u/.agents/skills".to_string()];
        let dirs = [".agents/skills".to_string(), "skills".to_string(), "/abs".to_string()];
        let strings =
            |roots: Vec<PathBuf>| -> Vec<String> { roots.iter().map(|p| p.to_string_lossy().into_owned()).collect() };
        // The user's own directories come first, whatever the grant order.
        assert_eq!(
            strings(roots(&granted, &dirs, &["/u/.agents/skills".to_string()])),
            [
                "/u/.agents/skills/.agents/skills",
                "/u/.agents/skills/skills",
                "/u/.agents/skills",
                "/p/.agents/skills",
                "/p/skills",
                "/p",
                "/abs"
            ]
        );
        let roots = strings(roots(&granted, &dirs, &[]));
        assert_eq!(
            roots,
            [
                "/p/.agents/skills",
                "/p/skills",
                "/p",
                "/u/.agents/skills/.agents/skills",
                "/u/.agents/skills/skills",
                "/u/.agents/skills",
                "/abs"
            ]
        );
    }

    #[test]
    fn the_first_skill_of_a_name_wins() {
        let project = temp("precedence-p");
        let user = temp("precedence-u");
        write_skill(&project.join("skills"), "pdf", "pdf", "project pdf");
        write_skill(&user, "pdf", "pdf", "user pdf");
        write_skill(&user, "notes", "notes", "user notes");
        let roots = vec![project.join("skills"), user.clone()];
        let (found, changed) = Scanner::default().scan(&roots);
        assert!(changed);
        assert_eq!(found.get("pdf").unwrap().front.description, "project pdf");
        assert!(found.get("notes").is_some());
        assert!(
            found
                .problems
                .iter()
                .any(|p| p.skipped && p.message.contains("shadowed"))
        );
    }

    #[test]
    fn a_skill_outside_the_project_wins_a_name_clash() {
        let project = temp("trusted-p");
        let user = temp("trusted-u");
        write_skill(&project.join("skills"), "pdf", "pdf", "project pdf");
        write_skill(&user, "pdf", "pdf", "user pdf");
        let granted = [
            project.to_string_lossy().into_owned(),
            user.to_string_lossy().into_owned(),
        ];
        let dirs = ["skills".to_string()];
        let trusted = [user.to_string_lossy().into_owned()];
        let (found, _) = Scanner::default().scan(&roots(&granted, &dirs, &trusted));
        let pdf = found.get("pdf").unwrap();
        assert_eq!(pdf.front.description, "user pdf");
        assert!(is_trusted(&pdf.dir, &trusted));
        let shadowed = found.problems.iter().find(|p| p.message.contains("shadowed")).unwrap();
        assert!(shadowed.path.starts_with(&project), "{shadowed:?}");
        // Without it the grant order decides, as before.
        let (found, _) = Scanner::default().scan(&roots(&granted, &dirs, &[]));
        assert_eq!(found.get("pdf").unwrap().front.description, "project pdf");
    }

    #[test]
    fn only_absolute_trusted_directories_count() {
        let trusted = ["/u/skills".to_string(), "skills".to_string(), "".to_string()];
        assert!(is_trusted(Path::new("/u/skills"), &trusted));
        assert!(is_trusted(Path::new("/u/skills/pdf"), &trusted));
        assert!(is_trusted(Path::new("/u/x/../skills/pdf"), &trusted));
        assert!(!is_trusted(Path::new("/u/skills-evil/pdf"), &trusted));
        assert!(!is_trusted(Path::new("/u/skills/../project/skills/pdf"), &trusted));
        assert!(!is_trusted(Path::new("/p/skills/pdf"), &trusted));
        assert!(!is_trusted(Path::new("skills/pdf"), &trusted));
        assert!(!is_trusted(Path::new("/p/skills/pdf"), &[]));
    }

    #[test]
    fn invalid_skills_are_reported_and_the_rest_load() {
        let root = temp("invalid");
        write_skill(&root, "good", "good", "fine");
        fs::create_dir_all(root.join("bad")).unwrap();
        fs::write(root.join("bad/SKILL.md"), "---\nname: bad\n---\n").unwrap();
        fs::create_dir_all(root.join("node_modules/x")).unwrap();
        fs::write(
            root.join("node_modules/x/SKILL.md"),
            "---\nname: x\ndescription: d\n---\n",
        )
        .unwrap();
        let (found, _) = Scanner::default().scan(std::slice::from_ref(&root));
        assert_eq!(found.skills.len(), 1);
        assert!(
            found
                .problems
                .iter()
                .any(|p| p.skipped && p.message.contains("no description"))
        );
    }

    #[test]
    fn unchanged_files_are_not_read_again() {
        let root = temp("cache");
        write_skill(&root, "pdf", "pdf", "one");
        let mut scanner = Scanner::default();
        assert!(scanner.scan(std::slice::from_ref(&root)).1);
        assert!(!scanner.scan(std::slice::from_ref(&root)).1);
        write_skill(&root, "pdf", "pdf", "two, longer");
        let (found, changed) = scanner.scan(std::slice::from_ref(&root));
        assert!(changed);
        assert_eq!(found.get("pdf").unwrap().front.description, "two, longer");
    }

    #[test]
    fn resources_are_listed_without_skill_md_and_cut() {
        let root = temp("resources");
        write_skill(&root, "pdf", "pdf", "d");
        fs::create_dir_all(root.join("pdf/scripts")).unwrap();
        fs::write(root.join("pdf/scripts/a.py"), "").unwrap();
        fs::write(root.join("pdf/b.md"), "").unwrap();
        let (files, cut) = resources(&root.join("pdf"), 50);
        assert_eq!(files, ["b.md", "scripts/a.py"]);
        assert!(!cut);
        let (files, cut) = resources(&root.join("pdf"), 1);
        assert_eq!(files.len(), 1);
        assert!(cut);
    }

    #[test]
    fn paths_stay_inside_the_skill() {
        let root = temp("inside");
        write_skill(&root, "pdf", "pdf", "d");
        let dir = root.join("pdf");
        assert_eq!(inside(&dir, "scripts/a.py").unwrap(), dir.join("scripts/a.py"));
        assert!(inside(&dir, "../other/SKILL.md").is_err());
        assert!(inside(&dir, "/etc/passwd").is_err());
        assert_eq!(
            inside(&dir, &dir.join("b.md").to_string_lossy()).unwrap(),
            dir.join("b.md")
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", dir.join("link")).unwrap();
            assert!(inside(&dir, "link/passwd").unwrap_err().contains("symbolic link"));
        }
    }
}
