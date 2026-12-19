//! Per-operation contexts and transient authentication, independent logical leases.
use super::*;
use std::sync::atomic::Ordering;
struct Completion {
    api: Arc<Api>,
    loop_: usize,
    volume: bool,
    failure: Option<Failure>,
    done: bool,
}
unsafe extern "C" fn finished(object: Ptr, result: Ptr, data: Ptr) {
    // SAFETY: The per-operation context and boxed callback data stay live until the native finish callback ran. Obj retains each referenced GIO object and strings stay live across each synchronous call.
    let c = unsafe { &mut *(data as *mut Completion) };
    c.done = true;
    let mut error = std::ptr::null_mut();
    // SAFETY: The per-operation context and boxed callback data stay live until the native finish callback ran. Obj retains each referenced GIO object and strings stay live across each synchronous call.
    let ok = unsafe {
        if c.volume {
            (c.api.g_volume_mount_finish)(object, result, &raw mut error)
        } else {
            (c.api.g_file_mount_enclosing_volume_finish)(object, result, &raw mut error)
        }
    };
    if ok == 0 {
        c.failure = Some(c.api.failure(error));
    }
    // SAFETY: The per-operation context and boxed callback data stay live until the native finish callback ran. Obj retains each referenced GIO object and strings stay live across each synchronous call.
    unsafe {
        (c.api.g_main_loop_quit)(c.loop_ as Ptr);
    }
}
struct Auth {
    native: Arc<Native>,
    handle: Handle,
    interactive: bool,
    cancelled: std::sync::atomic::AtomicBool,
}
unsafe extern "C" fn password(
    operation: Ptr,
    _message: *const libc::c_char,
    _username: *const libc::c_char,
    _domain: *const libc::c_char,
    flags: libc::c_int,
    data: Ptr,
) {
    // SAFETY: The per-operation context and boxed callback data stay live until the native finish callback ran. Obj retains each referenced GIO object and strings stay live across each synchronous call.
    let auth = unsafe { &*(data as *const Auth) };
    let native = &auth.native;
    let api = &native.api;
    if !auth.interactive {
        // SAFETY: The per-operation context and boxed callback data stay live until the native finish callback ran. Obj retains each referenced GIO object and strings stay live across each synchronous call.
        unsafe {
            (api.g_mount_operation_reply)(operation, 1);
        }
        return;
    }
    let serial = native
        .next_challenge
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
        .unwrap_or_else(|_| std::process::exit(1));
    let (tx, rx) = mpsc::sync_channel(1).expect("create GVfs response channel");
    native
        .challenges
        .lock()
        .unwrap()
        .insert(auth.handle.clone(), ChallengeWait { serial, answer: tx });
    native.emit(Event::Challenge {
        handle: auth.handle.clone(),
        challenge: AuthChallenge {
            serial,
            message: "This connection needs your sign-in details.".into(),
            default_username: String::new(),
            default_domain: String::new(),
            need_password: flags & 1 != 0,
            need_username: flags & 2 != 0,
            need_domain: flags & 4 != 0,
            anonymous_supported: flags & 16 != 0,
        },
    });
    // The native callback waits outside every service/native mutex. The input
    // reader admits only the exact mount+serial; cancellation closes this wait.
    let answer = rx.recv().unwrap_or(AuthAnswer::Cancel);
    match answer {
        // SAFETY: The per-operation context and boxed callback data stay live until the native finish callback ran. Obj retains each referenced GIO object and strings stay live across each synchronous call.
        AuthAnswer::Cancel => unsafe {
            auth.cancelled.store(true, Ordering::Release);
            (api.g_mount_operation_reply)(operation, 1);
        },
        AuthAnswer::Credentials {
            username,
            domain,
            password,
            anonymous,
        } => {
            let username = CString::new(username).unwrap();
            let domain = CString::new(domain).unwrap();
            let password = CString::new(password).unwrap();
            // SAFETY: The per-operation context and boxed callback data stay live until the native finish callback ran. Obj retains each referenced GIO object and strings stay live across each synchronous call.
            unsafe {
                (api.g_mount_operation_set_username)(operation, username.as_ptr());
                (api.g_mount_operation_set_domain)(operation, domain.as_ptr());
                (api.g_mount_operation_set_password)(operation, password.as_ptr());
                (api.g_mount_operation_set_anonymous)(operation, anonymous as i32);
                (api.g_mount_operation_set_password_save)(operation, 0);
                (api.g_mount_operation_reply)(operation, 0);
            }
        }
    }
}
unsafe extern "C" fn question(
    operation: Ptr,
    _message: *const libc::c_char,
    _choices: *const *const libc::c_char,
    data: Ptr,
) {
    // SAFETY: The per-operation context and boxed callback data stay live until the native finish callback ran. Obj retains each referenced GIO object and strings stay live across each synchronous call.
    let auth = unsafe { &*(data as *const Auth) };
    // SAFETY: The operation is live throughout this synchronous signal callback.
    unsafe { refuse_question(&auth.native.api, operation) }
}
/// Refuse unsupported native questions without choosing any offered answer.
///
/// # Safety
/// `operation` must be a live GMountOperation from `api`.
unsafe fn refuse_question(api: &Api, operation: Ptr) {
    // GVfs 1.54.4 and 1.60.3 gvfs_accept_certificate ignore the aborted flag
    // and accept the default choice zero even after ABORTED. UNHANDLED makes
    // handled=false, so the original TLS failure survives. An upstream report
    // about the ignored aborted flag would make sense; no override is offered.
    // https://github.com/GNOME/gvfs/blob/1.54.4/daemon/gvfsdaemonutils.c
    // SAFETY: The caller retains the operation through this synchronous reply.
    unsafe { (api.g_mount_operation_reply)(operation, 2) }
}
fn classify_password_cancellation(mut failure: Failure, cancelled: bool) -> Failure {
    // GVfs SMB returns G_IO_ERROR_FAILED_HANDLED on aborted password; map to Cancelled only if this
    // operation cancelled.
    if cancelled
        && failure
            .native
            .as_ref()
            .is_some_and(|n| n.domain == "g-io-error-quark" && n.code == 30)
    {
        failure.kind = FailureKind::Cancelled;
        failure.message = "The connection was cancelled.".into();
    }
    failure
}

fn operation(
    native: &Arc<Native>,
    handle: &Handle,
    interactive: bool,
) -> (Obj, Box<Auth>, libc::c_ulong) {
    let op = native
        .api
        // SAFETY: The per-operation context and boxed callback data stay live until the native finish callback ran. Obj retains each referenced GIO object and strings stay live across each synchronous call.
        .owned(unsafe { (native.api.g_mount_operation_new)() })
        .unwrap();
    let mut auth = Box::new(Auth {
        native: Arc::clone(native),
        handle: handle.clone(),
        interactive,
        cancelled: std::sync::atomic::AtomicBool::new(false),
    });
    // SAFETY: The per-operation context and boxed callback data stay live until the native finish callback ran. Obj retains each referenced GIO object and strings stay live across each synchronous call.
    let signal = unsafe {
        (native.api.g_signal_connect_data)(
            op.ptr(),
            c"ask-password".as_ptr(),
            Some(std::mem::transmute::<
                unsafe extern "C" fn(
                    Ptr,
                    *const libc::c_char,
                    *const libc::c_char,
                    *const libc::c_char,
                    libc::c_int,
                    Ptr,
                ),
                unsafe extern "C" fn(),
            >(password)),
            (&raw mut *auth).cast(),
            None,
            0,
        )
    };
    // SAFETY: The per-operation context and boxed callback data stay live until the native finish callback ran. Obj retains each referenced GIO object and strings stay live across each synchronous call.
    unsafe {
        (native.api.g_signal_connect_data)(
            op.ptr(),
            c"ask-question".as_ptr(),
            Some(std::mem::transmute::<
                unsafe extern "C" fn(Ptr, *const libc::c_char, *const *const libc::c_char, Ptr),
                unsafe extern "C" fn(),
            >(question)),
            (&raw mut *auth).cast(),
            None,
            0,
        );
    }
    (op, auth, signal)
}
// A reservation fences mount/unmount transitions without holding a mutex
// across native I/O or a person's authentication answer. Listing and imports
// remain independent; conflicting connection transitions explicitly return Busy.
struct Transition<'a>(&'a std::sync::atomic::AtomicBool);
impl Drop for Transition<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
fn transition(native: &Native) -> Result<Transition<'_>, Failure> {
    native
        .mount_transition
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .map(|_| Transition(&native.mount_transition))
        .map_err(|_| busy())
}
pub fn mount(
    native: &Arc<Native>,
    handle: Handle,
    device_key: Option<String>,
    transport: Transport,
    uri: String,
    interactive: bool,
) {
    let _reservation = match transition(native) {
        Ok(r) => r,
        Err(failure) => {
            native.emit(Event::MountFailed {
                handle,
                retained: false,
                failure,
            });
            return;
        }
    };
    let bound = endpoint::bound("gvfs.mount_attempt", 1800);
    let fence = match native.endpoint.fence(Arc::clone(&bound)) {
        Ok(f) => f,
        Err(failure) => {
            native.emit(Event::MountFailed {
                handle,
                retained: false,
                failure,
            });
            return;
        }
    };
    let result = (|| -> Result<(Option<PathBuf>, Capabilities), Failure> {
        use seeddesk_core::system_executables::*;
        let missing = |_| {
            Failure::new(
                FailureKind::MissingPackage,
                "Install the distribution support package for this connection type.",
            )
        };
        match transport {
            Transport::Mtp => {
                GVFS_MTP.resolve("MTP backend").map_err(missing)?;
                GVFS_MTP_MONITOR.resolve("MTP discovery").map_err(missing)?;
            }
            Transport::Gphoto => {
                GVFS_GPHOTO2.resolve("camera backend").map_err(missing)?;
                GVFS_GPHOTO2_MONITOR
                    .resolve("camera discovery")
                    .map_err(missing)?;
            }
            Transport::Smb => {
                GVFS_SMB.resolve("SMB backend").map_err(missing)?;
            }
            Transport::Dav | Transport::Davs => {
                GVFS_DAV.resolve("WebDAV backend").map_err(missing)?;
            }
            Transport::Nfs => {
                GVFS_NFS.resolve("NFS backend").map_err(missing)?;
            }
            Transport::SmbServer => {
                GVFS_SMB_BROWSE
                    .resolve("SMB share list backend")
                    .map_err(missing)?;
            }
        }
        if !transport.accepts(&uri) {
            return Err(Failure::new(
                FailureKind::Unsupported,
                "The address does not match this connection type.",
            ));
        }
        let baseline = native.endpoint.refresh()?;
        let volume = if let Some(key) = &device_key {
            let volumes = native.volumes.lock().unwrap();
            Some(volumes.get(key).ok_or_else(stale)?.clone())
        } else {
            None
        };
        let existing = native
            .mounts
            .lock()
            .unwrap()
            .iter()
            .find(|(_, m)| m.uri == uri && m.device_key == device_key)
            .map(|(h, m)| (h.clone(), m.retiring));
        if existing.as_ref().is_some_and(|(_, retiring)| *retiring) {
            return Err(busy());
        }
        let api = &native.api;
        // SAFETY: native objects retain the loaded public GIO ABI; URI text is
        // live through construction, and no presentation object grants routing.
        let file = api
            .owned(unsafe {
                (api.g_file_new_for_uri)(CString::new(uri.as_str()).unwrap().as_ptr())
            })
            .ok_or_else(stale)?;
        let root = if let Some((_, v, _)) = &volume {
            // SAFETY: retained current GVolume returns one owned activation root.
            api.owned(unsafe { (api.g_volume_get_activation_root)(v.ptr()) })
                .ok_or_else(stale)?
        } else {
            file.clone()
        };
        let already = if existing.is_some() {
            true
        } else if let Some((_, v, _)) = &volume {
            // SAFETY: this presentation value only avoids a redundant native
            // mount call. Complete tuple ownership still decides admission below.
            api.owned(unsafe { (api.g_volume_get_mount)(v.ptr()) })
                .is_some()
        } else {
            false
        };
        if !already {
            let context = Context::new(api);
            let (op, auth, _signal) = operation(native, &handle, interactive);
            let mut completion = Box::new(Completion {
                api: Arc::clone(api),
                loop_: context.loop_,
                volume: volume.is_some(),
                failure: None,
                done: false,
            });
            // SAFETY: completion/auth/context remain live through the actual
            // native finish. No GCancellable can manufacture an early local
            // terminal callback; actor owns the encompassing absolute deadline.
            unsafe {
                if let Some((_, v, _)) = &volume {
                    (api.g_volume_mount)(
                        v.ptr(),
                        0,
                        op.ptr(),
                        std::ptr::null_mut(),
                        finished,
                        (&raw mut *completion).cast(),
                    );
                } else {
                    (api.g_file_mount_enclosing_volume)(
                        file.ptr(),
                        0,
                        op.ptr(),
                        std::ptr::null_mut(),
                        finished,
                        (&raw mut *completion).cast(),
                    );
                }
            }
            if !completion.done {
                context.run();
            }
            // SAFETY: disconnect only this operation's retained authentication data.
            unsafe {
                (api.g_signal_handlers_disconnect_matched)(
                    op.ptr(),
                    16,
                    0,
                    0,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    (&raw const *auth).cast_mut().cast(),
                );
            }
            native.challenges.lock().unwrap().remove(&handle);
            if let Some(failure) = completion.failure {
                let failure =
                    classify_password_cancellation(failure, auth.cancelled.load(Ordering::Acquire));
                if endpoint::uncertain(&failure) {
                    native.endpoint.fatal(failure);
                }
                if !failure
                    .native
                    .as_ref()
                    .is_some_and(|n| n.domain == "g-io-error-quark" && n.code == 17)
                {
                    return Err(failure);
                }
            }
        }
        native.endpoint.refresh()?;
        // SAFETY: GIO conversion supplies only an advertised selector, never
        // identity or mounted-directory evidence; the attempt fence bounds it.
        let advertised = api.string(unsafe {(api.g_file_get_path)(root.ptr())}).unwrap_or_else(||native.endpoint.fatal(Failure::new(FailureKind::Unsupported,"The connection cannot identify its native folder. Refresh the source list to restart it.")));
        let lease = {
            let mut registry = native.endpoint.registry.lock().unwrap();
            let lease = match registry.claim(
                handle.clone(),
                &advertised,
                transport,
                device_key.as_deref(),
                &baseline,
            ) {
                Ok(lease) => lease,
                Err(failure) if failure.kind == FailureKind::Io => {
                    drop(registry);
                    native.endpoint.fatal(failure)
                }
                Err(failure) => return Err(failure),
            };
            native.mounts.lock().unwrap().insert(
                handle.clone(),
                NativeMount {
                    uri: uri.clone(),
                    device_key: device_key.clone(),
                    retiring: false,
                },
            );
            lease
        };
        if let Some(key) = &device_key {
            let current = native.volumes.lock().unwrap();
            let saved = volume.as_ref().ok_or_else(stale)?;
            if !current
                .get(key)
                .is_some_and(|v| v.0 == saved.0 && v.2 == saved.2)
            {
                return Err(stale());
            }
        }
        let info = native_info::query(native, lease.clone(), endpoint::bound("gvfs.query", 60))?;
        if info.kind != ObjectKind::Directory {
            return Err(Failure::new(
                FailureKind::Unsupported,
                "The selected connection folder is not a directory.",
            ));
        }
        if native.cancelled.lock().unwrap().contains(&handle) {
            return Err(Failure::new(
                FailureKind::Cancelled,
                "The operation was cancelled.",
            ));
        }
        let capabilities = native_info::capabilities(native, lease, transport);
        if native.cancelled.lock().unwrap().contains(&handle) {
            return Err(Failure::new(
                FailureKind::Cancelled,
                "The operation was cancelled.",
            ));
        }
        if !native.endpoint.registry.lock().unwrap().current(&handle) {
            return Err(stale());
        }
        Ok((
            capabilities
                .read_only_projection
                .then(|| PathBuf::from(advertised)),
            capabilities,
        ))
    })();
    match result {
        Ok((advertised_root, capabilities)) => native.emit(Event::Mounted {
            handle,
            advertised_root,
            capabilities,
        }),
        Err(failure) => {
            // Only a positively claimed lease may be cleaned up. A stale
            // observation cannot unmount an old/foreign tuple by URI.
            if native.endpoint.registry.lock().unwrap().current(&handle) {
                let _ = release(native, &handle, None, Arc::clone(&bound));
            }
            let retained = native.endpoint.registry.lock().unwrap().current(&handle);
            native.emit(Event::MountFailed {
                handle,
                retained,
                failure,
            });
        }
    }
    fence.store(true, Ordering::Release);
}
pub fn unmount(native: &Arc<Native>, ticket: u64, handle: Handle) {
    let mut receipt =
        unmount_receipt::NativeResult::at(unmount_receipt::Boundary::TransitionRejected);
    let result = transition(native).and_then(|_reservation| {
        release(
            native,
            &handle,
            Some(&mut receipt),
            endpoint::bound("gvfs.unmount", 1800),
        )
    });
    native.emit(Event::Unmounted {
        ticket,
        handle,
        failure: result.err(),
        receipt: Some(receipt),
    });
}
fn release(
    native: &Arc<Native>,
    handle: &Handle,
    mut receipt: Option<&mut unmount_receipt::NativeResult>,
    bound: Arc<seeddesk_core::clock::Until>,
) -> Result<(), Failure> {
    if let Some(r) = &mut receipt {
        r.boundary = unmount_receipt::Boundary::LeaseMissing;
    }
    let lease = {
        let mut registry = native.endpoint.registry.lock().unwrap();
        let lease = registry.lease(handle)?;
        if registry.members(handle).len() > 1 {
            registry.detach(handle);
            native.mounts.lock().unwrap().remove(handle);
            if let Some(r) = &mut receipt {
                r.boundary = unmount_receipt::Boundary::LogicalAliasRelease;
            }
            return Ok(());
        }
        if let Some(mount) = native.mounts.lock().unwrap().get_mut(handle) {
            mount.retiring = true;
        }
        lease
    };
    let response = match native.endpoint.call(
        lease.clone(),
        "Unmount",
        vec![
            crate::dbus::Value::Str(String::new()),
            crate::dbus::Value::ObjectPath("/".into()),
            crate::dbus::Value::Uint32(0),
        ],
        endpoint::Kind::Simple,
        None,
        bound,
    ) {
        Ok(response) => response,
        Err(failure) => {
            if let Some(r) = receipt {
                r.boundary = match failure.kind {
                    FailureKind::Stale => unmount_receipt::Boundary::LeaseMissing,
                    FailureKind::Busy => unmount_receipt::Boundary::NativeAdmissionRejected,
                    _ => unmount_receipt::Boundary::EndpointLost,
                };
            }
            if native.endpoint.registry.lock().unwrap().current(handle) {
                if let Some(m) = native.mounts.lock().unwrap().get_mut(handle) {
                    m.retiring = false;
                }
            }
            return Err(failure);
        }
    };
    if let Some(r) = &mut receipt {
        r.boundary = unmount_receipt::Boundary::EndpointReply;
    }
    if response.message.kind == crate::dbus::MessageKind::Error {
        let (failure, error) = native.api.reply_failure(&response.message);
        if let Some(r) = receipt {
            r.native_error = error;
        }
        // A preceding authenticated Unmounted remains real retirement even if
        // the original finish reports an error. Do not resurrect its lease.
        if native.endpoint.registry.lock().unwrap().current(handle) {
            if let Some(mount) = native.mounts.lock().unwrap().get_mut(handle) {
                mount.retiring = false;
            }
        }
        return Err(failure);
    }
    let handles = native
        .endpoint
        .registry
        .lock()
        .unwrap()
        .remove(&lease.key)?;
    native.retire(handles);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_cancel_classification_requires_its_callback_and_exact_native_handled_result() {
        for (cancelled, domain, code, kind) in [
            (true, "g-io-error-quark", 30, FailureKind::Cancelled),
            (false, "g-io-error-quark", 30, FailureKind::Io),
            (true, "g-io-error-quark", 0, FailureKind::Io),
            (true, "other-domain", 30, FailureKind::Io),
        ] {
            let mut failure = Failure::new(FailureKind::Io, "Original failure");
            failure.native = Some(NativeFailure {
                domain: domain.into(),
                code,
            });
            let result = classify_password_cancellation(failure.clone(), cancelled);
            assert_eq!(result.kind, kind);
            assert_eq!(result.native, failure.native);
            if kind == FailureKind::Io {
                assert_eq!(result, failure);
            }
        }
        let failure = Failure::new(FailureKind::Io, "No native evidence");
        assert_eq!(
            classify_password_cancellation(failure.clone(), true),
            failure
        );
    }

    #[test]
    fn native_questions_refuse_without_selecting_a_certificate_override() {
        let api = Api::load().unwrap();
        // SAFETY: GIO returns an owned operation retained through signal emission.
        let operation = api.owned(unsafe { (api.g_mount_operation_new)() }).unwrap();
        unsafe extern "C" fn replied(_operation: Ptr, result: libc::c_int, data: Ptr) {
            // SAFETY: The test retains its result slot until synchronous reply returns.
            unsafe { *data.cast::<libc::c_int>() = result };
        }
        let mut result: libc::c_int = -1;
        // SAFETY: The callback matches GMountOperation::reply's public ABI and
        // its result slot stays live until after the operation is dropped.
        unsafe {
            (api.g_signal_connect_data)(
                operation.ptr(),
                c"reply".as_ptr(),
                Some(std::mem::transmute::<
                    unsafe extern "C" fn(Ptr, libc::c_int, Ptr),
                    unsafe extern "C" fn(),
                >(replied)),
                (&raw mut result).cast(),
                None,
                0,
            );
            refuse_question(&api, operation.ptr());
        }
        assert_eq!(
            result, 2,
            "an unsupported question must return UNHANDLED, not ABORTED with the default choice"
        );
        drop(operation);
    }
}
