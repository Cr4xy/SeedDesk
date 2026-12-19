# Recorded merge conflicts

SeedDesk retains host-started merge observations below the common Git directory's `seeddesk/merge-history/`, independently of chat retirement and activity-log compaction. Agents may read them; only host processes write them.

```sh
python3 scripts/merge_history.py
python3 scripts/merge_history.py --since YYYY-MM-DD --limit 40
python3 scripts/merge_history.py --json
```

The report ranks paths by conflicted incidents (`--since` selects first observations from UTC midnight). One unordered pair of exact input commits is one incident (including retries and reversed merges); each path counts once per incident and historical names remain separate after renames. Rates divide conflicted incidents by finished incidents involving the path (only complete path observations count). JSON also includes attempts, source identities, overlaps, and observed resolutions. These frequencies do not decide whether a file needs splitting or a resolution preserved intent.

## What is retained

- `attempts/`: records inputs, merge bases, changed paths (union of comparisons across multiple merge bases), Git version, source, times, result, unmerged paths, and clean result commits.
- `resolutions/`: records observed resolutions or aborts (a resolution may include follow-up work, so its timestamp is not a repair-duration measure).
- `pending/`: retains outstanding observations across restarts.
- Writes are atomic; recording errors leave Git's result unchanged. Unreadable and unfinished records remain explicit unknowns; absent history is reported as unavailable. Contents, diffs, command output, and chat text are not retained here.

## Coverage

Agent/terminal Git commands, rebases, and cherry-picks are outside its coverage; some resolutions remain unknown until a later clean observation. Reconstructing old merges is inference, not recorded evidence. Object names are retained without retention refs, so abandoned objects may eventually be collected.
