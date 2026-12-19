//! Tool names are unique in a tools stack.
//!
//! A tools hook lists its own tools and those of the hooks below it, and
//! takes the calls it knows by name. Two hooks with a tool of one name
//! would shadow each other without a word: the gates and the model would
//! see one hook's description of a tool that another hook runs. So the
//! host refuses it:
//!
//! - **When a session starts and when a reload applies**, the host asks
//!   each hook of every tools stack what it lists, works out which names
//!   each hook adds ([`attribute`]), and refuses a name two hooks add, or
//!   one hook adds twice, with an error that names the tool and the hooks
//!   ([`owners`]). Each name's hook is remembered as its owner.
//! - **While the session runs**, a hook's list can change (a skill
//!   appears, a server's tools change). Whenever a list the host hands to
//!   the driver, to a hook outside the stack or to the gates holds a name
//!   more than once, the host works out again who lists it ([`settle`]).
//!   The name stays with its owner: the hook that had it at the last
//!   check, else the lister nearest the head of the stack, which then
//!   keeps it. The other entries are dropped from the list, with one
//!   warning in the log for each name. A call goes down the stack from
//!   its head, so a hook above the owner that lists the name would take
//!   the owner's calls: such a call is refused instead.
//!
//! The host only compares names. It reads nothing else of a tool and
//! decides nothing about a call that the names do not decide.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;

use crate::bindings::types::{HookError, ToolSpec};

/// What each of `count` hooks of a stack adds to the tools of the hooks
/// below it, head first. `list_at(i)` is what hook `i` lists: its own
/// tools and those below it. `below` is what the end of the stack lists.
pub(super) async fn attribute<F, Fut>(
    count: usize,
    list_at: F,
    mut below: Vec<ToolSpec>,
) -> Result<Vec<Vec<ToolSpec>>, HookError>
where
    F: Fn(usize) -> Fut,
    Fut: Future<Output = Result<Vec<ToolSpec>, HookError>>,
{
    let mut own = Vec::with_capacity(count);
    for index in (0..count).rev() {
        let listed = list_at(index).await?;
        own.push(added(&listed, &below));
        below = listed;
    }
    own.reverse();
    Ok(own)
}

/// The tools in `upper`, a hook's list, that are not from `lower`, the
/// list of the hook below it: by name, as many as `upper` has more of. A
/// tool the hook passes on changed (another description) is still the
/// lower hook's.
fn added(upper: &[ToolSpec], lower: &[ToolSpec]) -> Vec<ToolSpec> {
    let mut rest: Vec<&ToolSpec> = lower.iter().collect();
    let mut unmatched = Vec::new();
    for spec in upper {
        match rest.iter().position(|below| *below == spec) {
            Some(found) => {
                rest.swap_remove(found);
            }
            None => unmatched.push(spec),
        }
    }
    unmatched
        .into_iter()
        .filter(|spec| match rest.iter().position(|below| below.name == spec.name) {
            Some(found) => {
                rest.swap_remove(found);
                false
            }
            None => true,
        })
        .cloned()
        .collect()
}

/// A tool name two hooks of a stack add, or one hook adds twice: the
/// hooks by their place in the stack, the one nearer the head first.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Duplicate {
    pub(super) tool: String,
    pub(super) first: usize,
    pub(super) second: usize,
}

/// The hook that adds each name, by its place in the stack, given what
/// each hook adds ([`attribute`]); or the first name that has two.
pub(super) fn owners(own: &[Vec<ToolSpec>]) -> Result<BTreeMap<String, usize>, Duplicate> {
    let mut owners = BTreeMap::new();
    for (index, specs) in own.iter().enumerate() {
        for spec in specs {
            if let Some(first) = owners.insert(spec.name.clone(), index) {
                return Err(Duplicate {
                    tool: spec.name.clone(),
                    first,
                    second: index,
                });
            }
        }
    }
    Ok(owners)
}

/// The names `listed` holds more than once.
pub(super) fn repeated(listed: &[ToolSpec]) -> BTreeSet<&str> {
    let mut seen = BTreeSet::new();
    listed
        .iter()
        .filter(|spec| !seen.insert(spec.name.as_str()))
        .map(|spec| spec.name.as_str())
        .collect()
}

/// A name several hooks list while the session runs, settled.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Settled {
    pub(super) tool: String,
    /// The hook that keeps the name, by its place in the stack; none when
    /// no hook of the stack adds it (the end of the stack lists it twice).
    pub(super) owner: Option<usize>,
    /// The other hooks that list it, head first; empty when the owner
    /// lists it twice itself.
    pub(super) dropped: Vec<usize>,
    /// The hook above the owner that would take the owner's calls, if
    /// there is one: calls to the tool are refused while it lists it.
    pub(super) taken_by: Option<usize>,
}

/// `listed` with each repeated name once, and what was settled for each.
/// `own` is what each hook adds ([`attribute`]) and `owner_of` the place
/// of the hook that owned a name at the last check, if it is still in the
/// stack.
pub(super) fn settle(
    listed: Vec<ToolSpec>,
    own: &[Vec<ToolSpec>],
    owner_of: impl Fn(&str) -> Option<usize>,
) -> (Vec<ToolSpec>, Vec<Settled>) {
    let names: Vec<String> = repeated(&listed).into_iter().map(str::to_string).collect();
    let mut settled = Vec::new();
    let mut kept: BTreeMap<String, Option<ToolSpec>> = BTreeMap::new();
    for tool in names {
        let listers: Vec<usize> = own
            .iter()
            .enumerate()
            .filter(|(_, specs)| specs.iter().any(|spec| spec.name == tool))
            .map(|(index, _)| index)
            .collect();
        let owner = owner_of(&tool)
            .filter(|owner| listers.contains(owner))
            .or_else(|| listers.first().copied());
        let spec = owner.and_then(|owner| own[owner].iter().find(|spec| spec.name == tool).cloned());
        kept.insert(tool.clone(), spec);
        settled.push(Settled {
            taken_by: listers.first().copied().filter(|head| Some(*head) != owner),
            dropped: listers.into_iter().filter(|index| Some(*index) != owner).collect(),
            owner,
            tool,
        });
    }
    // The owner's entry, where the name first stood; without an owner, the
    // first entry.
    let mut placed = BTreeSet::new();
    let tools = listed
        .into_iter()
        .filter_map(|spec| match kept.get(&spec.name) {
            None => Some(spec),
            Some(_) if !placed.insert(spec.name.clone()) => None,
            Some(owned) => Some(owned.clone().unwrap_or(spec)),
        })
        .collect();
    (tools, settled)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, description: &str) -> ToolSpec {
        ToolSpec {
            name: name.to_string(),
            description: description.to_string(),
            input_schema: "{}".to_string(),
            ext: Vec::new(),
        }
    }

    fn names(specs: &[ToolSpec]) -> Vec<String> {
        specs
            .iter()
            .map(|spec| format!("{}:{}", spec.name, spec.description))
            .collect()
    }

    /// What each hook of a stack adds, when hook `i` lists `own[i]` and
    /// then what is below it, as the SDK's hooks do.
    async fn attributed(own: &[Vec<ToolSpec>]) -> Vec<Vec<String>> {
        let lists: Vec<Vec<ToolSpec>> = (0..own.len()).map(|from| own[from..].concat()).collect();
        attribute(
            own.len(),
            |index| std::future::ready(Ok(lists[index].clone())),
            Vec::new(),
        )
        .await
        .unwrap()
        .iter()
        .map(|specs| names(specs))
        .collect()
    }

    #[tokio::test]
    async fn each_hook_is_attributed_the_names_it_adds() {
        let own = [
            vec![tool("shell", "a")],
            vec![],
            vec![tool("read", "b"), tool("write", "b")],
        ];
        assert_eq!(
            attributed(&own).await,
            [vec!["shell:a"], vec![], vec!["read:b", "write:b"]]
        );
        // Also when two hooks add the same name, with the same text or not.
        let clash = [vec![tool("read", "mine")], vec![tool("read", "b")]];
        assert_eq!(attributed(&clash).await, [vec!["read:mine"], vec!["read:b"]]);
        let same = [vec![tool("read", "b")], vec![tool("read", "b")]];
        assert_eq!(attributed(&same).await, [vec!["read:b"], vec!["read:b"]]);
    }

    #[tokio::test]
    async fn a_hook_that_appends_or_rewrites_is_attributed_only_what_it_adds() {
        // As `aw-skills` lists: the tools below first, then its own.
        let below = vec![tool("read", "b")];
        let upper = vec![tool("read", "b"), tool("skill_read", "s")];
        let lists = [upper, below];
        let own = attribute(2, |index| std::future::ready(Ok(lists[index].clone())), Vec::new())
            .await
            .unwrap();
        assert_eq!(names(&own[0]), ["skill_read:s"]);
        assert_eq!(names(&own[1]), ["read:b"]);

        // A middleware that describes a lower tool differently adds none.
        assert_eq!(added(&[tool("read", "rewritten")], &[tool("read", "b")]), []);
        // One that also adds a tool of that name adds one.
        let added = added(&[tool("read", "mine"), tool("read", "rewritten")], &[tool("read", "b")]);
        assert_eq!(added.len(), 1);
    }

    #[tokio::test]
    async fn a_failed_list_fails_the_attribution() {
        let failed = attribute(
            1,
            |_| std::future::ready(Err(HookError::Failed("down".to_string()))),
            Vec::new(),
        )
        .await;
        assert_eq!(failed, Err(HookError::Failed("down".to_string())));
    }

    #[test]
    fn a_name_two_hooks_add_or_one_adds_twice_is_a_duplicate() {
        let unique = [vec![tool("a", "")], vec![tool("b", ""), tool("c", "")]];
        assert_eq!(
            owners(&unique).unwrap(),
            BTreeMap::from([("a".to_string(), 0), ("b".to_string(), 1), ("c".to_string(), 1)])
        );
        let two_hooks = [vec![tool("a", "")], vec![], vec![tool("a", "")]];
        assert_eq!(
            owners(&two_hooks),
            Err(Duplicate {
                tool: "a".to_string(),
                first: 0,
                second: 2
            })
        );
        let one_hook = [vec![], vec![tool("a", ""), tool("a", "")]];
        assert_eq!(
            owners(&one_hook),
            Err(Duplicate {
                tool: "a".to_string(),
                first: 1,
                second: 1
            })
        );
    }

    #[test]
    fn a_later_duplicate_below_the_owner_is_dropped() {
        // `fs` (place 1) owned `read`; `mcp` (place 2, below) lists it later.
        let own = [
            vec![tool("shell", "")],
            vec![tool("read", "fs")],
            vec![tool("read", "mcp")],
        ];
        let listed = own.concat();
        let (tools, settled) = settle(listed, &own, |name| (name == "read").then_some(1));
        assert_eq!(names(&tools), ["shell:", "read:fs"]);
        assert_eq!(
            settled,
            [Settled {
                tool: "read".to_string(),
                owner: Some(1),
                dropped: vec![2],
                taken_by: None,
            }]
        );
    }

    #[test]
    fn a_later_duplicate_above_the_owner_does_not_take_its_calls() {
        // `mcp` (place 2) owned `read`; `fs` (place 0, above) lists it later.
        let own = [vec![tool("read", "fs")], vec![], vec![tool("read", "mcp")]];
        let (tools, settled) = settle(own.concat(), &own, |name| (name == "read").then_some(2));
        assert_eq!(names(&tools), ["read:mcp"], "the owner's entry is the one listed");
        assert_eq!(
            settled,
            [Settled {
                tool: "read".to_string(),
                owner: Some(2),
                dropped: vec![0],
                taken_by: Some(0),
            }]
        );
    }

    #[test]
    fn a_name_without_an_owner_goes_to_the_hook_nearest_the_head() {
        let own = [vec![], vec![tool("x", "one")], vec![tool("x", "two")]];
        let (tools, settled) = settle(own.concat(), &own, |_| None);
        assert_eq!(names(&tools), ["x:one"]);
        assert_eq!(settled[0].owner, Some(1));
        assert_eq!(settled[0].dropped, [2]);
        assert_eq!(settled[0].taken_by, None);
        // An owner that no longer lists the name has lost it.
        let (_, settled) = settle(own.concat(), &own, |_| Some(0));
        assert_eq!(settled[0].owner, Some(1));
    }

    #[test]
    fn a_hook_that_lists_a_name_twice_keeps_one_entry() {
        let own = [vec![tool("x", "one"), tool("x", "two")]];
        let (tools, settled) = settle(own.concat(), &own, |_| None);
        assert_eq!(names(&tools), ["x:one"]);
        assert_eq!(
            settled,
            [Settled {
                tool: "x".to_string(),
                owner: Some(0),
                dropped: vec![],
                taken_by: None,
            }]
        );
        // Names listed once are untouched and keep their order.
        let listed = vec![tool("a", ""), tool("x", "1"), tool("b", ""), tool("x", "2")];
        let (tools, _) = settle(listed, &[vec![]], |_| None);
        assert_eq!(names(&tools), ["a:", "x:1", "b:"]);
    }
}
