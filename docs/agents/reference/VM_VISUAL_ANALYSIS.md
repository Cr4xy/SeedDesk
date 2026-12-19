# VM screenshot-analysis CPU benchmark

```sh
python3 tests/vm/benchmark_visual_analysis.py \
    --trials 6 --output .artifacts/visual-analysis/measured.json
```

Optional positional PPM paths replace the synthetic fixtures. Compares production `vm_acceptance/visual.py` helpers against independent `visual_analysis_reference.py` scanners, checking equivalence before and after timing (a mismatch fails the diagnostic). Retains source/fixture checksums and needs no Git history.

## Workloads and measurement

- Fixtures cover caret/full-frame and row-band scans, arrows, rare/dense colours, ambiguity and flood fill at 160×120, 800×600 and 1600×900.
- Both sides warm once, alternate order, and reread/decode each PPM; only pure predicate tables are cached (`--iterations` sets calls per sample; `--trials` sets alternating pairs).
- JSON retains raw wall/process-CPU samples, per-call medians, equivalent results, geometry, source/fixture checksums, Python/affinity and host load/pressure. Page cache and other workloads are uncontrolled.
- Paired helper observations do not establish display performance or whole-gate savings; retain raw reports with any claim.

## Implementation and predicates

- `_match_mask` combines byte predicate planes; colour counting uses its population count and preserves incomplete-pixel behavior.
- Component scans retain reference four-neighbour connectivity, solidity, dimensions and ambiguity rules, with clipping before connectivity and tolerance one; dense components still incur flood fill.
- Arrows retain the complete two-colour shape at tolerance two; candidate area bounds the first matched row, not the hotspot.

## Correctness and observation boundaries

- `test_vm_visual_analysis.py` covers tolerance endpoints, clipping, edges, connectivity, ambiguity/noise, arrow pixels, geometry, replaced filenames, truncation and Git-free benchmark identity. Full-size timing stays opt-in.
- Image matching does not prove input delivery. Keep actual input, current geometry and positive completion observations; faster scanning is no substitute for waiting on the required state. Measure changed capture frequency separately.
