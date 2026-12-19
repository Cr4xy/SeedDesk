//! Bulk rename plan: non-empty `find` does exact substring replacement; empty `find` uses `replace`
//! as a 1-based `#`-padded template preserving the last-dot extension. Refuses collisions with any
//! existing entry—even one also being renamed—for order-independent, non-overwriting renames
//! (re-checked on disk by the worker).

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rename {
    pub path: PathBuf,
    pub from: String,
    pub to: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// A new name is not one a file may have; the reason is the one a single
    /// rename gives ([`crate::files::name_complaint`]).
    Unusable {
        name: String,
    },
    Twice {
        name: String,
    },
    Taken {
        name: String,
    },
    Unchanged,
}

/// Every rename the typed texts mean, in the order the entries were given,
/// and the first reason they cannot all happen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// The entries whose name changes. Entries the texts leave alone are not
    /// in it, so carrying it out touches nothing it does not rename.
    pub renames: Vec<Rename>,
    /// How many entries were asked about, renamed or not.
    pub asked: usize,
    pub problem: Option<Problem>,
}

impl Plan {
    pub fn ready(&self) -> bool {
        self.problem.is_none() && !self.renames.is_empty()
    }
}

/// Plan renaming `entries` — each a path and the name it has now, in the
/// order they are shown — in a directory whose entries are called
/// `directory`.
pub fn plan<'a>(
    entries: &[(PathBuf, String)],
    directory: impl IntoIterator<Item = &'a str>,
    find: &str,
    replace: &str,
) -> Plan {
    let width = entries.len().to_string().len();
    let mut renames = Vec::new();
    for (index, (path, name)) in entries.iter().enumerate() {
        let to = if find.is_empty() {
            numbered(name, replace, index + 1, width)
        } else {
            name.replace(find, replace)
        };
        if to != *name {
            renames.push(Rename {
                path: path.clone(),
                from: name.clone(),
                to,
            });
        }
    }
    let problem = problem(&renames, entries, directory);
    Plan {
        renames,
        asked: entries.len(),
        problem,
    }
}

fn problem<'a>(
    renames: &[Rename],
    entries: &[(PathBuf, String)],
    directory: impl IntoIterator<Item = &'a str>,
) -> Option<Problem> {
    if renames.is_empty() {
        return Some(Problem::Unchanged);
    }
    if let Some(rename) = renames
        .iter()
        .find(|rename| crate::files::name_complaint(&rename.to).is_some())
    {
        return Some(Problem::Unusable {
            name: rename.to.clone(),
        });
    }
    let mut given: HashMap<&str, usize> = HashMap::new();
    for rename in renames {
        *given.entry(rename.to.as_str()).or_default() += 1;
    }
    if let Some(rename) = renames.iter().find(|rename| given[rename.to.as_str()] > 1) {
        return Some(Problem::Twice {
            name: rename.to.clone(),
        });
    }
    let held: HashSet<&str> = directory.into_iter().collect();
    let chosen: HashSet<&str> = entries.iter().map(|(_, name)| name.as_str()).collect();
    renames
        .iter()
        .find(|rename| held.contains(rename.to.as_str()) || chosen.contains(rename.to.as_str()))
        .map(|rename| Problem::Taken {
            name: rename.to.clone(),
        })
}

fn numbered(name: &str, pattern: &str, number: usize, width: usize) -> String {
    let mut out = String::with_capacity(pattern.len() + width);
    let mut run = 0;
    for character in pattern.chars().chain(std::iter::once('\0')) {
        if character == '#' {
            run += 1;
            continue;
        }
        if run > 0 {
            out.push_str(&format!("{number:0>digits$}", digits = run.max(width)));
            run = 0;
        }
        if character != '\0' {
            out.push(character);
        }
    }
    if let Some(extension) = extension(name) {
        if !out.ends_with(extension) {
            out.push_str(extension);
        }
    }
    out
}

/// A file's extension with its dot, when it has one. A name that only starts
/// with a dot is hidden rather than all extension.
fn extension(name: &str) -> Option<&str> {
    let dot = name.rfind('.')?;
    (dot > 0 && dot + 1 < name.len()).then(|| &name[dot..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(names: &[&str]) -> Vec<(PathBuf, String)> {
        names
            .iter()
            .map(|name| (PathBuf::from("/d").join(name), (*name).to_owned()))
            .collect()
    }

    fn names(plan: &Plan) -> Vec<&str> {
        plan.renames
            .iter()
            .map(|rename| rename.to.as_str())
            .collect()
    }

    #[test]
    fn finding_text_replaces_it_everywhere_and_leaves_other_names_alone() {
        let plan = plan(
            &entries(&["IMG_1.jpg", "IMG_IMG_2.jpg", "notes.txt"]),
            [],
            "IMG_",
            "Paris_",
        );
        assert_eq!(names(&plan), ["Paris_1.jpg", "Paris_Paris_2.jpg"]);
        assert_eq!(plan.asked, 3);
        assert!(plan.ready());
    }

    #[test]
    fn an_empty_find_numbers_the_entries_in_order_and_keeps_every_extension() {
        let given = entries(&["b.jpg", "a.jpeg", ".hidden", "plain", "trip.d"]);
        let plan = plan(&given, [], "", "Holiday #");
        assert_eq!(
            names(&plan),
            [
                "Holiday 1.jpg",
                "Holiday 2.jpeg",
                "Holiday 3",
                "Holiday 4",
                "Holiday 5.d"
            ]
        );
        let many: Vec<String> = (0..12).map(|n| format!("{n}.png")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let plan = super::plan(&entries(&many), [], "", "#-x");
        assert_eq!(plan.renames[0].to, "01-x.png");
        assert_eq!(plan.renames[11].to, "12-x.png");
        let plan = super::plan(&entries(&["a.png"]), [], "", "###.png");
        assert_eq!(names(&plan), ["001.png"]);
    }

    #[test]
    fn a_plan_that_would_replace_anything_is_refused_before_it_starts() {
        let plan = plan(&entries(&["a.txt", "b.txt"]), [], "", "same");
        assert_eq!(
            plan.problem,
            Some(Problem::Twice {
                name: "same.txt".into()
            })
        );
        let plan = super::plan(&entries(&["a.txt"]), ["kept.txt"], "a", "kept");
        assert_eq!(
            plan.problem,
            Some(Problem::Taken {
                name: "kept.txt".into()
            })
        );
        // Another chosen entry's present name is held too, whatever order the
        // renames would happen in.
        let plan = super::plan(&entries(&["a", "b"]), [], "a", "b");
        assert_eq!(plan.problem, Some(Problem::Taken { name: "b".into() }));
        let plan = super::plan(&entries(&["a"]), [], "a", "x/y");
        assert_eq!(plan.problem, Some(Problem::Unusable { name: "x/y".into() }));
        let plan = super::plan(&entries(&["a"]), [], "z", "y");
        assert_eq!(plan.problem, Some(Problem::Unchanged));
        assert!(!plan.ready());
    }
}
