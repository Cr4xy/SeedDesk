//! Explicit Open authority carried by an owned desktop choice, never by an
//! application option or by whether the selected host file happens to be writable.
use super::*;

const CHOICE_PREFIX: &str = "seeddesk-open-access-";

/// The policy envelope may carry one extra desktop-owned choice after the
/// application's maximum set. This checks transport shape only: the retained
/// `OpenAccessChoice` and its exact extraction remain the permission authority.
pub fn valid_policy_choice_count(request: &FileChooserRequest) -> bool {
    request.choices.len() <= portal::MAX_FILE_CHOOSER_CHOICES
        || (request.choices.len() == portal::MAX_FILE_CHOOSER_CHOICES + 1
            && matches!(
                request.kind,
                FileChooserKind::OpenFile {
                    directory: false,
                    ..
                }
            )
            && request.choices.last().is_some_and(|choice| {
                choice
                    .id
                    .strip_prefix(CHOICE_PREFIX)
                    .is_some_and(seeddesk_core::user_service_socket::is_lower_hex_32)
                    && choice.selected == "read_only"
                    && matches!(choice.options.as_slice(), [(read_only, _), (editable, _)]
                        if read_only == "read_only" && editable == "editable")
            }))
}

/// The worker's preparation boundary. Strip only the exact owned answer before
/// document mediation and public response composition. A failed extraction is a
/// preparation failure, never an inferred grant or a read-only retry fallback.
pub fn prepare_selection_with_choice(
    endpoint: Option<&DocumentEndpoint>,
    access: &CallerAccess,
    request: &FileChooserRequest,
    choice: Option<&OpenAccessChoice>,
    selection: &mut FileChooserSelection,
) -> Result<PreparedSelection> {
    let (public_request, open_access) = match choice {
        Some(choice) => choice.extract(request, selection)?,
        None => (request.clone(), OpenAccess::ReadOnly),
    };
    prepare_selection_with_access(endpoint, access, &public_request, selection, open_access)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpenAccess {
    #[default]
    ReadOnly,
    Editable,
}

/// The GUI supplies its labels when it inserts the choice. Retain this exact
/// identity with the outstanding question and consume only its answer.
pub struct OpenAccessChoice {
    index: usize,
    choice: portal::FileChooserChoice,
}

impl OpenAccessChoice {
    pub fn insert(
        request: &mut FileChooserRequest,
        label: &str,
        read_only: &str,
        editable: &str,
    ) -> Option<Self> {
        if !matches!(
            request.kind,
            FileChooserKind::OpenFile {
                directory: false,
                ..
            }
        ) {
            return None;
        }
        let id = loop {
            let id = format!("{CHOICE_PREFIX}{}", uuid::Uuid::new_v4().simple());
            if !request.choices.iter().any(|choice| choice.id == id) {
                break id;
            }
        };
        let choice = portal::FileChooserChoice {
            id,
            label: label.to_owned(),
            options: vec![
                ("read_only".to_owned(), read_only.to_owned()),
                ("editable".to_owned(), editable.to_owned()),
            ],
            selected: "read_only".to_owned(),
        };
        let owned = Self {
            index: request.choices.len(),
            choice: choice.clone(),
        };
        request.choices.push(choice);
        Some(owned)
    }

    /// Strip the desktop-owned choice from the public results and return the
    /// consent it conveyed. Missing, moved and stale answers grant nothing.
    /// The returned request is the original application's request again.
    pub fn extract(
        &self,
        request: &FileChooserRequest,
        selection: &mut FileChooserSelection,
    ) -> Result<(FileChooserRequest, OpenAccess)> {
        if !matches!(
            request.kind,
            FileChooserKind::OpenFile {
                directory: false,
                ..
            }
        ) || request.choices.len() != self.index + 1
            || request.choices.get(self.index) != Some(&self.choice)
            || selection.choices.len() != request.choices.len()
        {
            bail!("the Open access choice no longer belongs to this question");
        }
        let (id, value) = &selection.choices[self.index];
        if id != &self.choice.id {
            bail!("the Open access answer belongs to another question");
        }
        let access = match value.as_str() {
            "read_only" => OpenAccess::ReadOnly,
            "editable" => OpenAccess::Editable,
            _ => bail!("the Open access answer is invalid"),
        };
        let mut public = request.clone();
        public.choices.remove(self.index);
        selection.choices.remove(self.index);
        Ok((public, access))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chosen(request: &FileChooserRequest, path: &Path) -> FileChooserSelection {
        let mut selection = super::super::tests::selection(path, false);
        selection.choices = request
            .choices
            .iter()
            .map(|choice| (choice.id.clone(), choice.selected.clone()))
            .collect();
        selection.current_filter = request.current_filter.clone();
        selection
    }

    fn descriptor_mode(prepared: &PreparedSelection) -> i32 {
        use std::os::fd::AsRawFd;
        let descriptor = prepared._opened[0].descriptor().unwrap();
        // SAFETY: F_GETFL only inspects this live, retained selection descriptor.
        let flags = unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_GETFL) };
        flags & libc::O_ACCMODE
    }

    #[test]
    fn owned_access_preparation_uses_only_the_retained_answer_and_strips_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("selected.txt");
        seeddesk_atomic_file::write(&path, b"document").unwrap();
        let access = classify_caller(std::process::id()).unwrap();
        let mut request = super::super::tests::request(
            FileChooserKind::OpenFile {
                multiple: false,
                directory: false,
            },
            directory.path(),
        );
        request.choices = (0..portal::MAX_FILE_CHOOSER_CHOICES)
            .map(|index| portal::FileChooserChoice {
                id: if index == 0 {
                    "editable".into()
                } else {
                    format!("client-{index}")
                },
                label: "Application choice".into(),
                options: Vec::new(),
                selected: "true".into(),
            })
            .collect();
        let filter = portal::FileChooserFilter {
            label: "Text".into(),
            rules: vec![portal::FileChooserFilterRule {
                kind: 0,
                pattern: "*.txt".into(),
            }],
        };
        request.filters.push(filter.clone());
        request.current_filter = Some(filter.clone());
        let public_request = request.clone();
        let public_choices = chosen(&request, &path).choices;
        // An application choice called Editable is not consent to write.
        let mut app_answer = chosen(&request, &path);
        let prepared =
            prepare_selection_with_choice(None, &access, &request, None, &mut app_answer).unwrap();
        assert_eq!(descriptor_mode(&prepared), libc::O_RDONLY);
        assert_eq!(app_answer.choices, public_choices);
        drop(prepared);

        let owned =
            OpenAccessChoice::insert(&mut request, "Access", "Read-only", "Editable").unwrap();
        let retained_request = request.clone();
        assert_eq!(request.choices.len(), portal::MAX_FILE_CHOOSER_CHOICES + 1);
        for (answer, mode) in [("read_only", libc::O_RDONLY), ("editable", libc::O_RDWR)] {
            let mut selection = chosen(&request, &path);
            selection.choices.last_mut().unwrap().1 = answer.into();
            let prepared = prepare_selection_with_choice(
                None,
                &access,
                &request,
                Some(&owned),
                &mut selection,
            )
            .unwrap();
            assert_eq!(descriptor_mode(&prepared), mode);
            assert_eq!(prepared.uris, [file_uri(&path)]);
            assert_eq!(selection.choices, public_choices);
            assert_eq!(selection.current_filter, Some(filter.clone()));
            assert_eq!(
                request, retained_request,
                "preparation keeps the original retry question"
            );
        }
        assert_eq!(
            public_request.choices.len(),
            portal::MAX_FILE_CHOOSER_CHOICES
        );
    }

    #[test]
    fn failed_or_stale_access_preparation_keeps_the_original_retry_identity() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("selected");
        seeddesk_atomic_file::write(&path, b"document").unwrap();
        let access = classify_caller(std::process::id()).unwrap();
        let mut request = super::super::tests::request(
            FileChooserKind::OpenFile {
                multiple: false,
                directory: false,
            },
            directory.path(),
        );
        let owned =
            OpenAccessChoice::insert(&mut request, "Access", "Read-only", "Editable").unwrap();
        let retained = request.clone();
        let mut other = super::super::tests::request(request.kind.clone(), directory.path());
        OpenAccessChoice::insert(&mut other, "Access", "Read-only", "Editable").unwrap();
        let mut stale = chosen(&other, &path);
        stale.choices.last_mut().unwrap().1 = "editable".into();
        assert!(
            prepare_selection_with_choice(None, &access, &request, Some(&owned), &mut stale)
                .is_err()
        );
        for value in [None, Some("invalid")] {
            let mut invalid = chosen(&request, &path);
            if let Some(value) = value {
                invalid.choices[0].1 = value.into();
            } else {
                invalid.choices.clear();
            }
            assert!(prepare_selection_with_choice(
                None,
                &access,
                &request,
                Some(&owned),
                &mut invalid
            )
            .is_err());
        }
        let mut missing_file = chosen(&request, &directory.path().join("missing"));
        missing_file.choices[0].1 = "editable".into();
        assert!(prepare_selection_with_choice(
            None,
            &access,
            &request,
            Some(&owned),
            &mut missing_file
        )
        .is_err());
        assert!(
            missing_file.choices.is_empty(),
            "extraction preceded document validation"
        );
        assert_eq!(request, retained);
        let mut retry = chosen(&request, &path);
        retry.choices[0].1 = "editable".into();
        let prepared =
            prepare_selection_with_choice(None, &access, &request, Some(&owned), &mut retry)
                .unwrap();
        assert_eq!(descriptor_mode(&prepared), libc::O_RDWR);
        assert!(retry.choices.is_empty());
        assert_eq!(request, retained, "a retry adds no second owned choice");
    }

    #[test]
    fn explicit_access_is_owned_stripped_and_read_only_by_default() {
        let mut request = super::super::tests::request(
            FileChooserKind::OpenFile {
                multiple: false,
                directory: false,
            },
            Path::new("/"),
        );
        request.choices.push(portal::FileChooserChoice {
            id: "editable".into(),
            label: "Client choice".into(),
            options: vec![],
            selected: "true".into(),
        });
        let original = request.clone();
        let choice =
            OpenAccessChoice::insert(&mut request, "Access", "Read only", "Editable").unwrap();
        let mut selection = super::super::tests::selection(Path::new("/file"), false);
        selection.choices = request
            .choices
            .iter()
            .map(|c| (c.id.clone(), c.selected.clone()))
            .collect();
        let mut readonly = selection.clone();
        assert_eq!(
            choice.extract(&request, &mut readonly).unwrap(),
            (original.clone(), OpenAccess::ReadOnly)
        );
        assert_eq!(readonly.choices, [("editable".into(), "true".into())]);
        selection.choices.last_mut().unwrap().1 = "editable".into();
        let mut fresh = selection.clone();
        assert_eq!(
            choice.extract(&request, &mut fresh).unwrap(),
            (original, OpenAccess::Editable)
        );
        assert_eq!(fresh.choices, readonly.choices);
        selection.choices.last_mut().unwrap().1 = "true".into();
        assert!(choice.extract(&request, &mut selection).is_err());
    }

    #[test]
    fn stale_missing_or_repeated_access_answers_never_grant_editing() {
        let mut request = super::super::tests::request(
            FileChooserKind::OpenFile {
                multiple: false,
                directory: false,
            },
            Path::new("/"),
        );
        let choice =
            OpenAccessChoice::insert(&mut request, "Access", "Read only", "Editable").unwrap();
        let mut other = super::super::tests::request(request.kind.clone(), Path::new("/"));
        let _other =
            OpenAccessChoice::insert(&mut other, "Access", "Read only", "Editable").unwrap();
        let mut selected = super::super::tests::selection(Path::new("/file"), false);
        selected.choices = vec![(other.choices[0].id.clone(), "editable".into())];
        assert!(choice.extract(&request, &mut selected).is_err());
        selected.choices.clear();
        assert!(choice.extract(&request, &mut selected).is_err());
        selected.choices = vec![(request.choices[0].id.clone(), "editable".into())];
        choice.extract(&request, &mut selected).unwrap();
        assert!(choice.extract(&request, &mut selected).is_err());
        for kind in [
            FileChooserKind::SaveFile,
            FileChooserKind::OpenFile {
                multiple: false,
                directory: true,
            },
        ] {
            request.kind = kind;
            assert!(
                OpenAccessChoice::insert(&mut request, "Access", "Read only", "Editable").is_none()
            );
        }
    }
}
