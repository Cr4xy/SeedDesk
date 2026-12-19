use seeddesk_app_services::associations::{Resolution, Scope, Source};
use seeddesk_app_services::default_applications::{
    Choice, DefaultStatus, Selection, Snapshot, TypeState,
};
use seeddesk_app_services::open_with::{Program, ProgramKind};

fn program(id: &str) -> Program {
    Program {
        kind: ProgramKind::Entry,
        program: id.to_owned(),
        name: id.trim_end_matches(".desktop").to_owned(),
        detail: String::new(),
        claims: true,
        takes_file: true,
        default: false,
    }
}

pub(super) fn prepared_choice(
    selection: Selection,
    defaults: &[Option<&str>],
    candidates: &[&str],
) -> Choice {
    let programs: Vec<_> = candidates.iter().map(|id| program(id)).collect();
    Choice {
        types: selection
            .association_types()
            .unwrap()
            .into_iter()
            .zip(defaults)
            .map(|(kind, id)| TypeState {
                resolution: Resolution {
                    mime_type: kind,
                    effective: id.map(str::to_owned),
                    origin: id.map(|_| Source {
                        path: "/system/mimeapps.list".into(),
                        scope: Scope::System,
                    }),
                    ..Resolution::default()
                },
                short_default: false,
                default_status: id.map(|_| DefaultStatus::Available),
                candidates: programs.clone(),
                omitted: 0,
            })
            .collect(),
        selection,
        candidates: programs,
        can_reset: false,
    }
}

pub(super) fn prepared_snapshot() -> Snapshot {
    Snapshot {
        browser: prepared_choice(
            Selection::Browser,
            &[Some("alpha.desktop"), Some("alpha.desktop")],
            &["alpha.desktop", "beta.desktop"],
        ),
        mailer: prepared_choice(Selection::Mailer, &[None], &[]),
        file_manager: prepared_choice(Selection::FileManager, &[None], &[]),
        inspected: None,
        types: vec![
            "inode/directory".into(),
            "text/html".into(),
            "x-scheme-handler/https".into(),
        ],
        omitted_types: 3,
    }
}

pub(super) fn override_choice(choice: &mut Choice, ids: &[&str]) {
    choice.can_reset = true;
    for (row, id) in choice.types.iter_mut().zip(ids) {
        row.resolution.effective = Some((*id).to_owned());
        row.resolution.user_choice = Some((*id).to_owned());
        row.resolution.user_scope = Some(Scope::User);
        row.resolution.origin = Some(Source {
            path: "/user/mimeapps.list".into(),
            scope: Scope::User,
        });
    }
}
