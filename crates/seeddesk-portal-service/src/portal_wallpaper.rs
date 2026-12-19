//! Public Wallpaper request parsing and its bounded file-decoder worker.
use super::*;
use crate::portal_documents::wallpaper::WallpaperFile;
pub use crate::portal_documents::wallpaper::INTERFACE;

struct Options {
    token: String,
    parent: String,
    target: portal::WallpaperTarget,
}

fn parse(call: &Message, signature: &str) -> Result<Options> {
    if !has_signature(call, signature) {
        return Err(anyhow!("The background request has invalid arguments."));
    }
    let parent = call.body[0]
        .as_str()
        .filter(|parent| {
            parent.len() <= seeddesk_core::desktop_protocol::MAX_WINDOW_PARENT_HANDLE_BYTES
                && !parent.chars().any(char::is_control)
        })
        .context("The background request has an invalid parent window.")?
        .to_owned();
    let options = exact_dictionary(call.body.get(2))
        .context("The background request has invalid options.")?;
    if options
        .as_array()
        .is_none_or(|items| items.len() > portal::MAX_FILE_CHOOSER_OPTIONS)
    {
        return Err(anyhow!("The background request has too many options."));
    }
    let token = option_token(options, "handle_token")
        .map_err(|()| anyhow!("The background request has an invalid handle."))?;
    option_bool(options, "show-preview", false)
        .map_err(|()| anyhow!("The background preview option must be a boolean."))?;
    let target = match options.entry("set-on") {
        None => portal::WallpaperTarget::Background,
        Some(Value::Str(target)) => match target.as_str() {
            "background" => portal::WallpaperTarget::Background,
            "lockscreen" => portal::WallpaperTarget::Lockscreen,
            "both" => portal::WallpaperTarget::Both,
            _ => return Err(anyhow!("The requested background target is not supported.")),
        },
        _ => return Err(anyhow!("The background target must be text.")),
    };
    Ok(Options {
        token,
        parent,
        target,
    })
}

impl PortalService {
    pub fn handle_wallpaper(&mut self, call: &Message, caller_pid: Option<u32>) -> Message {
        if call.member.as_deref() == Some("SetWallpaperURI") {
            if let Err(error) = parse(call, "ssa{sv}") {
                return invalid(call, &error.to_string());
            }
            return Message::error_to(call, "org.freedesktop.DBus.Error.NotSupported", "Remote background images are not supported. Open the image locally and choose it as a file.");
        }
        if call.member.as_deref() != Some("SetWallpaperFile") {
            return unknown_method(call);
        }
        let options = match parse(call, "sha{sv}") {
            Ok(options) => options,
            Err(error) => return invalid(call, &error.to_string()),
        };
        let Some(owner) = call.sender.clone() else {
            return invalid(call, "The session bus did not identify the application.");
        };
        let Some(pid) = caller_pid.filter(|pid| *pid != 0) else {
            return not_allowed(call, "The requesting application could not be identified.");
        };
        let caller = match portal_documents::classify_caller(pid) {
            Ok(caller) => caller,
            Err(_) => {
                return not_allowed(
                    call,
                    "The requesting application's file access could not be identified.",
                )
            }
        };
        let Value::UnixFd(index) = call.body[1] else {
            return invalid(call, "The background request has no file descriptor.");
        };
        let descriptor = match call.unix_fd(index) {
            Ok(descriptor) => descriptor,
            Err(_) => {
                return invalid(
                    call,
                    "The background request has an invalid file descriptor.",
                )
            }
        };
        let request = handle_path(REQUEST_PREFIX, &owner, &options.token);
        if self.requests.len() >= portal::MAX_PORTAL_REQUESTS {
            return not_allowed(
                call,
                "The application has reached the portal request limit.",
            );
        }
        if !self.handles_available([request.as_str()]) {
            return invalid(call, "The background request handle was already used.");
        }
        let Some(worker) = self.worker_permit() else {
            return not_allowed(call, "The background worker is busy. Try again shortly.");
        };
        self.remember_handles([request.as_str()]);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.requests.insert(
            request.clone(),
            PortalRequest {
                owner,
                origin_pid: Some(pid),
                kind: RequestKind::Wallpaper,
                cancelled: cancelled.clone(),
            },
        );
        let policy = self.policy.clone();
        let answers = self.answers.clone();
        let cleanup = self.cleanup.clone();
        let handle = request.clone();
        thread::spawn(move || {
            let work = || -> Result<PolicyReply> {
                let file = WallpaperFile::from_descriptor(descriptor, caller)?;
                let prepared = file.prepare(&cancelled)?;
                if cancelled.load(Ordering::Acquire) {
                    return Ok(PolicyReply::Refused {
                        reason: Refusal::Cancelled,
                    });
                }
                let reply = policy_call_cancellable(
                    &policy,
                    &PolicyCall::Wallpaper {
                        request_handle: handle.clone(),
                        parent_window: options.parent,
                        target: options.target,
                        prepared_path: prepared.path().as_os_str().as_encoded_bytes().to_vec(),
                    },
                    Some(pid),
                    portal::FILE_CHOOSER_POLICY_TIMEOUT,
                    &cancelled,
                )?;
                drop(prepared);
                Ok(reply)
            };
            let outcome = match work() {
                Ok(reply) => Ok(reply),
                Err(_) if cancelled.load(Ordering::Acquire) => Ok(PolicyReply::Refused {
                    reason: Refusal::Cancelled,
                }),
                Err(_) => Err("The background image could not be prepared or applied.".into()),
            };
            cleanup.submit(
                &policy,
                PolicyCall::CancelRequest {
                    request_handle: handle.clone(),
                },
                Some(pid),
            );
            let _ = answers.send(WorkerAnswer {
                request: handle,
                outcome: WorkerOutcome::Policy(Box::new(outcome)),
                _worker: worker,
            });
        });
        Message::reply_to(call, vec![Value::ObjectPath(request)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn call(member: &str, target: Value) -> Message {
        Message::call("fixture", PORTAL_PATH, INTERFACE, member).with_body(vec![
            Value::Str(String::new()),
            Value::UnixFd(0),
            dictionary(vec![
                ("handle_token", Value::Str("wallpaper".into())),
                ("set-on", target),
            ]),
        ])
    }
    #[test]
    fn wallpaper_options_validate_target_parent_preview_and_owned_descriptor_shape() {
        for (target, expected) in [
            ("background", portal::WallpaperTarget::Background),
            ("lockscreen", portal::WallpaperTarget::Lockscreen),
            ("both", portal::WallpaperTarget::Both),
        ] {
            assert_eq!(
                parse(
                    &call("SetWallpaperFile", Value::Str(target.into())),
                    "sha{sv}"
                )
                .unwrap()
                .target,
                expected
            );
        }
        assert!(parse(&call("SetWallpaperFile", Value::Bool(true)), "sha{sv}").is_err());
        assert!(parse(
            &call("SetWallpaperFile", Value::Str("other".into())),
            "sha{sv}"
        )
        .is_err());
        let mut wrong = call("SetWallpaperFile", Value::Str("both".into()));
        wrong.body[2] = dictionary(vec![("show-preview", Value::Str("true".into()))]);
        assert!(parse(&wrong, "sha{sv}").is_err());
        wrong.body[0] = Value::Str("bad\nparent".into());
        assert!(parse(&wrong, "sha{sv}").is_err());
    }
}
