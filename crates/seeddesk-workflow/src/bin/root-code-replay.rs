//! Read-only historical replay through the ordinary account-mode root walk.
use anyhow::{bail, Context, Result};
use seeddesk_workflow::preview_closure::{
    closure_evidence, root_closure, source_observation_matches, GitRevisionTree, RevisionTree,
};
use serde::Serialize;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::{Path, PathBuf},
    process::Command,
    rc::Rc,
};

const CACHE_BYTES: usize = 128 * 1024 * 1024;
const MAX_RANGES: usize = 8192;

#[derive(Default)]
struct Blobs {
    entries: BTreeMap<String, Rc<Vec<u8>>>,
    order: VecDeque<String>,
    bytes: usize,
}
struct Cached<'a> {
    tree: GitRevisionTree,
    blobs: &'a RefCell<Blobs>,
    reads: &'a RefCell<BTreeSet<String>>,
}
impl RevisionTree for Cached<'_> {
    fn entries(&self) -> &BTreeMap<String, String> {
        self.tree.entries()
    }
    fn read(&self, path: &str) -> Result<Vec<u8>> {
        self.reads.borrow_mut().insert(path.to_owned());
        let object = self
            .entries()
            .get(path)
            .context("source is absent from the revision")?;
        if let Some(data) = self.blobs.borrow().entries.get(object) {
            return Ok((**data).clone());
        }
        let data = self.tree.read(path)?;
        let mut cache = self.blobs.borrow_mut();
        while cache.bytes + data.len() > CACHE_BYTES && !cache.order.is_empty() {
            let key = cache.order.pop_front().unwrap();
            if let Some(old) = cache.entries.remove(&key) {
                cache.bytes -= old.len();
            }
        }
        if data.len() <= CACHE_BYTES {
            cache.bytes += data.len();
            cache.order.push_back(object.clone());
            cache.entries.insert(object.clone(), Rc::new(data.clone()));
        }
        Ok(data)
    }
}

#[derive(Serialize)]
struct Range {
    base: String,
    head: String,
    held: bool,
    root_paths: Vec<String>,
    refusal: Option<String>,
}

fn git(root: &Path, arguments: &[&str]) -> Result<String> {
    let output = Command::new("/usr/bin/git")
        .args(arguments)
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .output()?;
    if !output.status.success() {
        bail!(
            "Git could not read the replay input: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    String::from_utf8(output.stdout).context("Git returned non-UTF-8 replay input")
}

fn run() -> Result<()> {
    let arguments: Vec<_> = std::env::args().skip(1).collect();
    if arguments.len() == 3
        && matches!(
            arguments[1].as_str(),
            "--explain-standing" | "--explain-root"
        )
    {
        let root = PathBuf::from(&arguments[0]);
        let common = PathBuf::from(
            git(
                &root,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?
            .trim(),
        );
        let oid = git(
            &root,
            &[
                "rev-parse",
                "--verify",
                &format!("{}^{{commit}}", arguments[2]),
            ],
        )?;
        let evidence = closure_evidence(
            &GitRevisionTree::at(&common, oid.trim())?,
            arguments[1] == "--explain-root",
        )?;
        println!("{}", serde_json::to_string(&evidence)?);
        return Ok(());
    }
    if arguments.len() == 3 && arguments[1] == "--closure" {
        let root = PathBuf::from(&arguments[0]);
        let common = PathBuf::from(
            git(
                &root,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )?
            .trim(),
        );
        let oid = git(
            &root,
            &[
                "rev-parse",
                "--verify",
                &format!("{}^{{commit}}", arguments[2]),
            ],
        )?;
        let closure = root_closure(&GitRevisionTree::at(&common, oid.trim())?)?;
        println!("{}", serde_json::to_string(&closure)?);
        return Ok(());
    }
    if arguments.len() != 4 {
        bail!("usage: root-code-replay REPOSITORY TIP SINCE UNTIL | REPOSITORY --closure|--explain-standing|--explain-root REVISION");
    }
    let root = PathBuf::from(&arguments[0]);
    let common = PathBuf::from(
        git(
            &root,
            &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        )?
        .trim(),
    );
    let tip = git(
        &root,
        &[
            "rev-parse",
            "--verify",
            &format!("{}^{{commit}}", arguments[1]),
        ],
    )?
    .trim()
    .to_owned();
    let commits = git(
        &root,
        &[
            "rev-list",
            "--first-parent",
            "--reverse",
            &format!("--since={}", arguments[2]),
            &format!("--until={}", arguments[3]),
            &tip,
        ],
    )?;
    let commits = commits.lines().collect::<Vec<_>>();
    if commits.len() > MAX_RANGES {
        bail!("the replay exceeds its {MAX_RANGES}-range bound");
    }
    let blobs = RefCell::new(Blobs::default());
    type Observation = (
        String,
        GitRevisionTree,
        Result<BTreeSet<String>, String>,
        BTreeSet<String>,
    );
    let mut previous: Option<Observation> = None;
    let mut held = 0;
    let mut refused = 0;
    for (index, head) in commits.iter().enumerate() {
        let base = git(&root, &["rev-parse", &format!("{head}^1")])?
            .trim()
            .to_owned();
        let (base_tree, base_closure, base_reads) = if let Some((oid, tree, closure, reads)) =
            previous.take().filter(|(oid, _, _, _)| *oid == base)
        {
            let _ = oid;
            (tree, closure, reads)
        } else {
            let tree = GitRevisionTree::at(&common, &base)?;
            let reads = RefCell::new(BTreeSet::new());
            let closure = root_closure(&Cached {
                tree: GitRevisionTree::at(&common, &base)?,
                blobs: &blobs,
                reads: &reads,
            })
            .map_err(|error| format!("{error:#}"));
            (tree, closure, reads.into_inner())
        };
        let head_tree = GitRevisionTree::at(&common, head)?;
        let reads = RefCell::new(BTreeSet::new());
        let head_closure = if base_closure.is_ok()
            && source_observation_matches(&base_tree, &head_tree, &base_reads)
        {
            reads.borrow_mut().extend(base_reads);
            base_closure.clone()
        } else {
            root_closure(&Cached {
                tree: GitRevisionTree::at(&common, head)?,
                blobs: &blobs,
                reads: &reads,
            })
            .map_err(|error| format!("{error:#}"))
        };
        let (paths, refusal) = match (&base_closure, &head_closure) {
            (Ok(base_inputs), Ok(head_inputs)) => {
                let paths = base_inputs
                    .union(head_inputs)
                    .filter(|path| base_tree.entries().get(*path) != head_tree.entries().get(*path))
                    .cloned()
                    .collect::<Vec<_>>();
                (paths, None)
            }
            (Err(error), _) | (_, Err(error)) => (Vec::new(), Some(error.clone())),
        };
        let row = Range {
            base,
            head: (*head).to_owned(),
            held: !paths.is_empty() || refusal.is_some(),
            root_paths: paths,
            refusal,
        };
        held += usize::from(row.held);
        refused += usize::from(row.refusal.is_some());
        println!("{}", serde_json::to_string(&row)?);
        if index % 25 == 0 {
            eprintln!(
                "Replayed {}/{} landings: {held} held, {refused} source refusals.",
                index + 1,
                commits.len()
            );
        }
        previous = Some((
            (*head).to_owned(),
            head_tree,
            head_closure,
            reads.into_inner(),
        ));
    }
    eprintln!(
        "Replay finished: {} landings, {held} held, {refused} source refusals.",
        commits.len()
    );
    Ok(())
}

fn main() {
    if let Err(error) = run() {
        eprintln!("Root-code replay failed: {error:#}");
        std::process::exit(1);
    }
}
