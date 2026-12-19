"""Bound future observation summaries while leaving source recordings intact."""
from collections import Counter

MAX_OPERATIONS = 512
MAX_GROUPS = 1024


def bounded_summary(summary):
    operations = summary['operations']
    if len(operations) <= MAX_OPERATIONS:
        return summary
    # The original summary already orders longest first. Preserve those exact
    # examples and aggregate every operation by semantic call site/outcome.
    groups = {}
    overflow = 0
    outcomes = Counter()
    for row in operations:
        outcomes[str(row.get('outcome'))] += 1
        key = (row.get('purpose'), row.get('call_site_id'), row.get('outcome'))
        if key not in groups and len(groups) >= MAX_GROUPS:
            overflow += 1
            continue
        group = groups.setdefault(key, dict(purpose=key[0], call_site_id=key[1], outcome=key[2],
                                            count=0, wall_seconds=0.0, max_wall_seconds=0.0,
                                            command_timeouts=0, recovery_barriers=0))
        wall = float(row.get('wall_seconds') or 0)
        group['count'] += 1
        group['wall_seconds'] += wall
        group['max_wall_seconds'] = max(group['max_wall_seconds'], wall)
        for field in ('command_timeouts', 'recovery_barriers'):
            group[field] += row.get('timing', {}).get(field, 0)
    return dict(summary, operations=operations[:MAX_OPERATIONS],
                operation_count=len(operations), outcomes=dict(outcomes), groups=list(groups.values()),
                omitted_operations=len(operations) - MAX_OPERATIONS,
                ungrouped_operations=overflow,
                detail_coverage='longest 512 operations; complete detail in vm-observations.jsonl',
                aggregates_are_non_additive=True)
