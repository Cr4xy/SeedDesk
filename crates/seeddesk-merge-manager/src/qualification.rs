use super::*;

pub(super) const QUALIFICATION_REPAIRS_ENV: &str = "SEEDDESK_GATE_REPAIRS";

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct QualificationRepair {
    pub(super) before: Vec<String>,
    pub(super) after: String,
}

#[derive(Debug, Serialize)]
pub(super) struct QualificationRepairs {
    schema: u32,
    base: String,
    head: String,
    pub(super) repairs: Vec<QualificationRepair>,
}

#[derive(Deserialize)]
#[serde(tag = "record", rename_all = "snake_case")]
enum ArchivedQualificationRecord {
    Proposal {},
    Repair { repair: Box<RepairRecord> },
}

/// Determines batch qualification ownership via git ancestry (not record age or authorship),
/// reading both live and archived repairs because batches can outlive bounded UI history; kept
/// separate from integration gate scope.
pub(super) fn qualification_repairs(shared: &Shared, base: &str) -> Result<QualificationRepairs> {
    let mut candidates: HashMap<String, Vec<QualificationRepair>> = HashMap::new();
    let mut retain = |repair: &RepairRecord| -> Result<()> {
        if repair.status != RepairStatus::Approved {
            return Ok(());
        }
        let after = repair
            .resulting_oid
            .as_ref()
            .ok_or_else(|| anyhow!("approved repair has no qualification result commit"))?;
        let mut before = vec![repair.before_oid.clone()];
        // Include target_oid in `before` for conflict repairs so checks imported unchanged from
        // either side aren't attributed to the repair.
        if repair.operation != GitOperationKind::ValidationFailure
            && repair.target_oid != repair.before_oid
        {
            before.push(repair.target_oid.clone());
        }
        let range = QualificationRepair {
            before,
            after: after.clone(),
        };
        candidates.entry(after.clone()).or_default().push(range);
        Ok(())
    };
    // Hold state lock while reading archive_path so archival moves and concurrent appends cannot
    // tear or drop records.
    let state = shared.lock_state()?;
    #[allow(clippy::disallowed_methods)]
    // host-open: the manager's own state folder, which every sandbox hides
    match File::open(&shared.paths.archive_path) {
        Ok(file) => {
            let mut reader = BufReader::new(file);
            loop {
                let mut line = String::new();
                // Bound each record without bounding how many repairs a
                // batch may contain. A partial archive is never an empty set.
                let count = Read::by_ref(&mut reader)
                    .take(MAX_MERGE_MANAGER_MESSAGE_BYTES as u64 + 1)
                    .read_line(&mut line)?;
                if count == 0 {
                    break;
                }
                ensure!(
                    count <= MAX_MERGE_MANAGER_MESSAGE_BYTES && line.ends_with('\n'),
                    "repair qualification archive contains an incomplete or oversized record"
                );
                let mut record: serde_json::Value =
                    serde_json::from_str(&line).context("read archived qualification repair")?;
                if let Some(repair) = record.get_mut("repair") {
                    retire_manager_run_repair_fields(repair);
                }
                if let ArchivedQualificationRecord::Repair { repair } =
                    serde_json::from_value(record).context("read archived qualification repair")?
                {
                    retain(&repair)?;
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("open repair qualification archive"),
    }
    for repair in &state.persistent.repairs {
        retain(repair)?;
    }
    drop(state);
    let head = git_stdout(&shared.paths.scratch_worktree, ["rev-parse", "HEAD"])?;
    let pending = git_range_candidates(
        shared,
        &shared.paths.scratch_worktree,
        base,
        &head,
        candidates.keys().cloned().collect(),
    )?;
    let mut repairs = Vec::new();
    for after in pending {
        let mut ranges = candidates
            .remove(&after)
            .expect("selected candidate exists");
        let range = ranges.pop().expect("candidate has qualification inputs");
        ensure!(
            ranges.iter().all(|previous| previous == &range),
            "repair records disagree about qualification inputs for {after}"
        );
        repairs.push(range);
    }
    repairs.sort_by(|left, right| left.after.cmp(&right.after));
    Ok(QualificationRepairs {
        schema: 1,
        base: base.to_owned(),
        head,
        repairs,
    })
}
