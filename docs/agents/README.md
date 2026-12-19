# Instruction ownership and requirement accounting

Keep root [AGENTS.md](../../AGENTS.md) short enough to read completely; it holds cross-cutting
rules and explicit specialized-reading triggers. These guides are active instructions read before
the named operation, never another mandatory full reading set.

## Ownership

- Root/topic guides: project policy; linked `reference/` manuals: implementation design and detail.
- Human documentation (Markdown outside `docs/agents/`, except `AGENTS.md` files and provenance
  records beside their material): short introduction within root `AGENTS.md`'s reading budget,
  never where a requirement lives.
- `crates/seeddesk-mutator-backend/src/agents/instructions.rs`: chat environment, communication,
  tool entry points and wait/recovery protocol.
- Generated workspace instructions: current paths/repository configuration.
- Tool descriptions/schemas: arguments, bounds and operation preconditions; common MCP server
  instructions stay short.
- Assemble only applicable roles: ordinary chats need final clean-commit acceptance; coordinator
  children get their gate-mode contract; coordinators and plan-keeping chats get their own
  contracts. Detailed guide requirements still apply in each role.

Editorial changes preserve human decisions, flake ownership, acceptance and reading triggers;
account for every requirement as retained, moved behind an explicit trigger, or deliberately
changed when the person decided so.

Review actual assembled instructions for both layouts, app-only work, ordinary chats, children
and coordinators. Keep role-isolation/reading-route tests and measure delivered instructions per
provider, including tools: source size alone proves neither context cost nor reliability.

## Which guide owns each requirement area

| Requirement area | Owner |
| --- | --- |
| Hot reload, profiling, locks, memory, frozen restart, install footprint, shared apps, models, live shell edits | [development.md](development.md) |
| Desktop measurement and workloads | [performance.md](performance.md) |
| Build/acceptance, mappings, cross-distribution/deterministic tests, VM approval/scenarios | [validation.md](validation.md) |
| Licenses, material declarations, crate standing/audits | [dependencies.md](dependencies.md) |
| Chat preparation/reading, decisions and question routing | [mutator.md](mutator.md) |
| Flake declaration/ownership/repair, hunting and Flake Gate | [flakes.md](flakes.md) |
| Full instruction reading, canonical protection, product text and redesign | [../../AGENTS.md](../../AGENTS.md) |

## Destinations of detailed Mutator operations

- [mutator.md](mutator.md): workspaces/offers, landing/restart/Release Gate/timed waits/completion,
  diagnosis, soaks, cards, questions/messages, trusted events, Take Over, VM labs, pictures,
  disclosure and timestamps.
- [validation.md](validation.md#recover-a-chat-gate-from-its-recorded-state): recovery decision table.
- [GATE_RESOURCE_SCHEDULING.md](reference/GATE_RESOURCE_SCHEDULING.md): current scheduler.
