//! Requested authoring work. One running snapshot and one replaceable waiting
//! snapshot per document; idle windows have no tool worker or periodic scan.
use crate::{
    authoring::{self, AuthoringError, EditPlan, MatchOptions},
    document::Version,
};
use seeddesk_app_storage::saved::OperationTask;
use std::{collections::HashMap, ops::Range, sync::Arc};

#[derive(Clone, Debug)]
pub enum Action {
    ReplaceAll {
        scope: Range<usize>,
        query: String,
        replacement: String,
        options: MatchOptions,
    },
    ReplaceCurrent {
        scope: Range<usize>,
        current: Range<usize>,
        query: String,
        replacement: String,
        options: MatchOptions,
    },
    IndentSelections {
        selections: Vec<Range<usize>>,
        prefix: String,
    },
    UnindentSelections {
        selections: Vec<Range<usize>>,
        tab_width: usize,
    },
    /// Comment out the touched lines with `token`, or take it away from them.
    ToggleLineComment {
        selections: Vec<Range<usize>>,
        token: &'static str,
    },
    SortUnique {
        selection: Range<usize>,
    },
    WordCount {
        scope: Range<usize>,
    },
}
impl Action {
    pub fn mutates(&self) -> bool {
        !matches!(self, Self::WordCount { .. })
    }
    /// Carry the action out on `text`, saying what went wrong in words for the window.
    pub fn run(&self, text: &str) -> Result<Outcome, crate::messages::Notice> {
        self.execute(text).map_err(refusal)
    }
    fn execute(&self, text: &str) -> Result<Outcome, AuthoringError> {
        let plan = match self {
            Self::ReplaceAll {
                scope,
                query,
                replacement,
                options,
            } => authoring::replace_all(text, scope.clone(), query, replacement, *options),
            Self::ReplaceCurrent {
                scope,
                current,
                query,
                replacement,
                options,
            } => authoring::replace_current(
                text,
                scope.clone(),
                current.clone(),
                query,
                replacement,
                *options,
            ),
            Self::IndentSelections { selections, prefix } => {
                line_selections(text, selections, |range| {
                    authoring::indent_lines(text, range, prefix)
                })
            }
            Self::UnindentSelections {
                selections,
                tab_width,
            } => line_selections(text, selections, |range| {
                authoring::unindent_lines(text, range, *tab_width)
            }),
            Self::ToggleLineComment { selections, token } => {
                authoring::toggle_line_comment(text, selections, token)
            }
            Self::SortUnique { selection } => authoring::sort_unique_lines(text, selection.clone()),
            Self::WordCount { scope } => {
                return authoring::word_count(text, scope.clone()).map(|words| Outcome::Words {
                    scope: scope.clone(),
                    words,
                })
            }
        }?;
        Ok(Outcome::Edits(plan))
    }
}

fn refusal(_: AuthoringError) -> crate::messages::Notice {
    crate::messages::notice(
        "The chosen text scope is no longer valid for this operation.",
        &[],
    )
}

/// Merge complete-line operations from all carets. Overlapping line selections
/// edit each prefix once. The receipt scope is the enclosing extent; edits
/// remain confined to the explicitly selected lines, including disjoint blocks.
fn line_selections(
    text: &str,
    selections: &[Range<usize>],
    mut plan_for: impl FnMut(Range<usize>) -> Result<EditPlan, AuthoringError>,
) -> Result<EditPlan, AuthoringError> {
    let mut edits = Vec::new();
    let mut scope: Option<Range<usize>> = None;
    for selection in selections {
        let plan = plan_for(selection.clone())?;
        scope = Some(match scope {
            Some(scope) => scope.start.min(plan.scope.start)..scope.end.max(plan.scope.end),
            None => plan.scope,
        });
        edits.extend(plan.edits);
    }
    edits.sort_by_key(|edit| (edit.range.start, edit.range.end));
    edits
        .dedup_by(|left, right| left.range == right.range && left.replacement == right.replacement);
    debug_assert!(edits.iter().all(|edit| edit.range.end <= text.len()));
    Ok(EditPlan {
        affected: edits.len(),
        edits,
        scope: scope.unwrap_or(0..0),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub id: String,
    pub version: Version,
    pub selection_revision: u64,
    pub ticket: u64,
}
#[derive(Clone)]
pub struct Request {
    pub origin: Origin,
    pub text: Arc<str>,
    pub action: Arc<Action>,
}
pub enum Outcome {
    Edits(EditPlan),
    Words { scope: Range<usize>, words: usize },
}
pub struct Answer {
    pub origin: Origin,
    pub result: Result<Outcome, crate::messages::Notice>,
}
struct Running {
    request: Request,
    task: OperationTask<Result<Outcome, AuthoringError>>,
    queued: Option<Request>,
}
pub struct Worker {
    /// Rung once an answer can be taken.
    wake: crate::wake::Wake,
    running: HashMap<String, Running>,
    ready: HashMap<String, (Answer, bool)>,
}
impl Worker {
    pub fn new(wake: crate::wake::Wake) -> Self {
        Self {
            wake,
            running: HashMap::new(),
            ready: HashMap::new(),
        }
    }

    pub fn busy(&self) -> bool {
        !self.running.is_empty() || !self.ready.is_empty()
    }

    pub fn submit(&mut self, request: Request) {
        if let Some(running) = self.running.get_mut(&request.origin.id) {
            running.queued = Some(request);
            return;
        }
        self.start(request);
    }
    fn start(&mut self, request: Request) {
        #[cfg(not(test))]
        let task = {
            let working = request.clone();
            OperationTask::start(
                move || Ok(working.action.execute(&working.text)),
                self.wake.ringer(),
            )
        };
        #[cfg(test)]
        let task: Result<_, String> = {
            let answer = request.action.execute(&request.text);
            self.wake.ring();
            Ok(OperationTask::ready(Ok(answer)))
        };
        match task {
            Ok(task) => {
                self.running.insert(
                    request.origin.id.clone(),
                    Running {
                        request,
                        task,
                        queued: None,
                    },
                );
            }
            Err(error) => {
                let mutates = request.action.mutates();
                self.ready.insert(
                    request.origin.id.clone(),
                    (
                        Answer {
                            origin: request.origin,
                            result: Err(error.into()),
                        },
                        mutates,
                    ),
                );
            }
        }
    }
    pub fn take(&mut self) -> Option<Answer> {
        if let Some(id) = self.ready.keys().next().cloned() {
            return self.ready.remove(&id).map(|(answer, _)| answer);
        }
        let (id, result) = self
            .running
            .iter()
            .find_map(|(id, running)| running.task.poll().map(|result| (id.clone(), result)))?;
        let running = self.running.remove(&id).expect("completed authoring work");
        if let Some(request) = running.queued {
            self.start(request);
        }
        Some(Answer {
            origin: running.request.origin,
            result: result
                .map_err(crate::messages::Notice::from)
                .and_then(|result| result.map_err(refusal)),
        })
    }
    pub fn pending(&self, id: &str, ticket: u64) -> bool {
        if self
            .ready
            .get(id)
            .is_some_and(|(answer, _)| answer.origin.ticket == ticket)
        {
            return true;
        }
        self.running.get(id).is_some_and(|running| {
            running.request.origin.ticket == ticket
                || running
                    .queued
                    .as_ref()
                    .is_some_and(|request| request.origin.ticket == ticket)
        })
    }
    pub fn pending_edits(&self, id: &str, ticket: u64) -> bool {
        if self
            .ready
            .get(id)
            .is_some_and(|(answer, mutates)| answer.origin.ticket == ticket && *mutates)
        {
            return true;
        }
        self.running.get(id).is_some_and(|running| {
            (running.request.origin.ticket == ticket && running.request.action.mutates())
                || running.queued.as_ref().is_some_and(|request| {
                    request.origin.ticket == ticket && request.action.mutates()
                })
        })
    }
    pub fn cancel(&mut self, id: &str) {
        self.ready.remove(id);
        if let Some(running) = self.running.get_mut(id) {
            running.queued = None;
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub id: String,
    pub before: Version,
    pub after: Version,
    pub scope: Range<usize>,
    pub affected: usize,
    /// Unicode-whitespace-separated nonempty runs; punctuation does not split a word.
    pub words: Option<usize>,
}
