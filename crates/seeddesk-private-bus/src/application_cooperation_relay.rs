//! One native conversation, with separate serial spaces in each direction.
//! Message cloning retains the original owned descriptor table; forwarding
//! never serializes descriptors through a byte-only intermediate format.

use std::collections::BTreeMap;

use anyhow::{bail, Context, Result};
use seeddesk_core::{
    application_cooperation::{NativeMethod, NativeRoute, ReturnedObject, ReverseCallback},
    dbus::{Connection, Message, MessageKind, Value, BUS_INTERFACE, BUS_PATH, BUS_SERVICE},
};

const UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
const INVALID_ARGUMENTS: &str = "org.freedesktop.DBus.Error.InvalidArgs";
const DISCONNECTED: &str = "org.freedesktop.DBus.Error.Disconnected";
const UNKNOWN_OBJECT: &str = "org.freedesktop.DBus.Error.UnknownObject";
const LIMITS_EXCEEDED: &str = "org.freedesktop.DBus.Error.LimitsExceeded";
/// Objects one caller may hold at once through one route. An input context
/// is one per window, so this bounds a misbehaving caller, not a person.
pub const MAX_RETURNED_OBJECTS: usize = 256;

pub fn signature(message: &Message) -> String {
    message.body.iter().map(Value::signature).collect()
}

pub fn declared_method<'a>(route: &'a NativeRoute, message: &Message) -> Option<&'a NativeMethod> {
    declared_target(route, message).map(|(method, _)| method)
}

fn interface_method<'a>(
    interfaces: &'a [seeddesk_core::application_cooperation::NativeInterface],
    message: &Message,
) -> Option<&'a NativeMethod> {
    interfaces
        .iter()
        .find(|interface| Some(interface.name.as_str()) == message.interface.as_deref())?
        .methods
        .iter()
        .find(|method| Some(method.member.as_str()) == message.member.as_deref())
}

/// The declared method a call names, and the returned object declaration
/// when it is addressed to one rather than to the route's own object. Which
/// caller holds that object is the conversation's question, not this one's.
pub fn declared_target<'a>(
    route: &'a NativeRoute,
    message: &Message,
) -> Option<(&'a NativeMethod, Option<&'a ReturnedObject>)> {
    if message.kind != MessageKind::MethodCall {
        return None;
    }
    let path = message.path.as_deref()?;
    if path == route.object_path {
        return interface_method(&route.interfaces, message).map(|method| (method, None));
    }
    route
        .interfaces
        .iter()
        .flat_map(|interface| &interface.methods)
        .filter_map(|method| method.returned_object.as_ref())
        .find(|object| object.admits(path))
        .and_then(|object| {
            interface_method(&object.interfaces, message).map(|method| (method, Some(object)))
        })
}

#[derive(Clone, Debug)]
struct ReturnAddress {
    sender: String,
    serial: u32,
}

impl ReturnAddress {
    fn of(message: &Message) -> Result<Self> {
        Ok(Self {
            sender: message
                .sender
                .clone()
                .context("the cooperation call has no sender")?,
            serial: message.serial,
        })
    }

    fn call(&self) -> Message {
        let mut call = Message::call(BUS_SERVICE, BUS_PATH, BUS_INTERFACE, "Unused");
        call.sender = Some(self.sender.clone());
        call.serial = self.serial;
        call
    }

    fn address(&self, message: &mut Message) {
        message.sender = None;
        message.destination = Some(self.sender.clone());
        message.reply_serial = Some(self.serial);
    }
}

struct Pending {
    address: ReturnAddress,
    output_signature: String,
    callback: Option<ReverseCallback>,
    returns: Option<ReturnedObject>,
    destroys: Option<String>,
}

pub struct Conversation {
    pub sender: String,
    pub recipient_owner: String,
    route: NativeRoute,
    native: BTreeMap<u32, Pending>,
    reverse: BTreeMap<u32, Pending>,
    objects: BTreeMap<String, ReturnedObject>,
}

impl Conversation {
    pub fn new(sender: String, recipient_owner: String, route: NativeRoute) -> Self {
        Self {
            sender,
            recipient_owner,
            route,
            native: BTreeMap::new(),
            reverse: BTreeMap::new(),
            objects: BTreeMap::new(),
        }
    }

    /// Whether the route can return objects, whose signals the remote
    /// connection must then be subscribed to before the first call.
    pub fn returns_objects(route: &NativeRoute) -> bool {
        route
            .interfaces
            .iter()
            .flat_map(|interface| &interface.methods)
            .any(|method| method.returned_object.is_some())
    }

    /// A declared signal from the recipient on an object it created for this
    /// sender. Producers commonly address these to their caller; a broadcast
    /// one reaches only the sender the object was returned to.
    fn declared_signal(&self, message: &Message) -> bool {
        message.kind == MessageKind::Signal
            && message.sender.as_deref() == Some(&self.recipient_owner)
            && message.unix_fd_count() == 0
            && message
                .path
                .as_deref()
                .and_then(|path| self.objects.get(path))
                .is_some_and(|object| {
                    object.signals.iter().any(|signal| {
                        message.interface.as_deref() == Some(signal.interface.as_str())
                            && message.member.as_deref() == Some(signal.member.as_str())
                            && signature(message) == signal.signature
                    })
                })
    }

    pub fn owns_reverse_reply(&self, message: &Message) -> bool {
        message
            .reply_serial
            .is_some_and(|serial| self.reverse.contains_key(&serial))
    }

    /// Conversations sharing one sender/recipient connection share its serial
    /// space. Choose exactly one pending native reply or declared callback
    /// before dispatching a remote frame to its conversation.
    pub fn accepts_remote(&self, message: &Message) -> bool {
        match message.kind {
            MessageKind::MethodReturn | MessageKind::Error => message
                .reply_serial
                .is_some_and(|serial| self.native.contains_key(&serial)),
            MessageKind::MethodCall => self
                .native
                .values()
                .filter_map(|pending| pending.callback.as_ref())
                .any(|callback| {
                    message.path.as_deref() == Some(&callback.object_path)
                        && message.interface.as_deref() == Some(&callback.interface)
                        && callback.methods.iter().any(|method| {
                            message.member.as_deref() == Some(&method.member)
                                && signature(message) == method.input_signature
                        })
                }),
            MessageKind::Signal => self.declared_signal(message),
        }
    }

    /// Admit only the exact declared path/interface/member and complete input
    /// signature, including unused entries in the descriptor table.
    pub fn forward(
        &mut self,
        local: &mut Connection,
        remote: &mut Connection,
        mut message: Message,
    ) -> Result<()> {
        if message.sender.as_deref() != Some(&self.sender) {
            bail!("the cooperation caller changed");
        }
        let Some((method, object)) = declared_target(&self.route, &message) else {
            return refuse(
                local,
                &message,
                UNKNOWN_METHOD,
                "This native method is not declared for cooperation.",
            );
        };
        let object = object.cloned();
        if let Some(object) = &object {
            let path = message.path.as_deref().unwrap_or_default();
            if self.objects.get(path) != Some(object) {
                return refuse(
                    local,
                    &message,
                    UNKNOWN_OBJECT,
                    "This object was not created for this caller.",
                );
            }
        }
        let method = method.clone();
        if method.returned_object.is_some() && self.objects.len() >= MAX_RETURNED_OBJECTS {
            return refuse(
                local,
                &message,
                LIMITS_EXCEEDED,
                "This caller holds as many objects as cooperation allows.",
            );
        }
        if signature(&message) != method.input_signature
            || !method.fd_policy.permits(message.unix_fd_count())
        {
            return refuse(
                local,
                &message,
                INVALID_ARGUMENTS,
                "This native call does not match its cooperation declaration.",
            );
        }
        let callback = match &method.reverse_callback {
            Some(callback) => match message.body.get(usize::from(callback.argument_index)) {
                Some(Value::ObjectPath(path)) if path == &callback.object_path => {
                    Some(callback.clone())
                }
                _ => {
                    return refuse(
                        local,
                        &message,
                        INVALID_ARGUMENTS,
                        "This native callback does not match its declared object.",
                    )
                }
            },
            None => None,
        };
        let destroys = object
            .as_ref()
            .filter(|object| object.destructor.as_deref() == Some(method.member.as_str()))
            .and(message.path.clone());
        let pending = message.expects_reply().then(|| Pending {
            address: ReturnAddress::of(&message).expect("the admitted call has a sender"),
            output_signature: method.output_signature.clone(),
            callback,
            returns: method.returned_object.clone(),
            destroys: destroys.clone(),
        });
        // A destructor nobody waits for still ends the object: the caller
        // has said it will not use it again.
        if !message.expects_reply() {
            if let Some(path) = &destroys {
                self.objects.remove(path);
            }
        }
        message.sender = None;
        message.destination = Some(self.recipient_owner.clone());
        let serial = match remote.send(message) {
            Ok(serial) if serial != 0 => serial,
            outcome => {
                if let Some(pending) = pending {
                    local.send(Message::error_to(
                        &pending.address.call(),
                        DISCONNECTED,
                        "The native application connection ended before delivery.",
                    ))?;
                }
                outcome?;
                bail!("the cooperation connection ended");
            }
        };
        if let Some(pending) = pending {
            self.native.insert(serial, pending);
        }
        Ok(())
    }

    /// Deliver the recipient's return or a declared reverse call. No other
    /// object on the sender's bus becomes reachable through this connection.
    pub fn receive_remote(
        &mut self,
        local: &mut Connection,
        remote: &mut Connection,
        mut message: Message,
    ) -> Result<()> {
        match message.kind {
            MessageKind::MethodReturn | MessageKind::Error => {
                let Some(serial) = message.reply_serial else {
                    return Ok(());
                };
                let Some(pending) = self.native.get(&serial) else {
                    return Ok(());
                };
                if message.sender.as_deref() != Some(&self.recipient_owner)
                    && !(message.kind == MessageKind::Error
                        && message.sender.as_deref() == Some(BUS_SERVICE))
                {
                    return Ok(());
                }
                if !valid_return(&message, &pending.output_signature) {
                    let pending = self.native.remove(&serial).expect("pending reply exists");
                    local.send(Message::error_to(
                        &pending.address.call(),
                        INVALID_ARGUMENTS,
                        "The native recipient returned an undeclared reply.",
                    ))?;
                    return Ok(());
                }
                let pending = self.native.remove(&serial).expect("pending reply exists");
                if message.kind == MessageKind::MethodReturn {
                    if let Some(object) = pending.returns {
                        let path = match message.body.get(usize::from(object.argument_index)) {
                            Some(Value::ObjectPath(path)) if object.admits(path) => path.clone(),
                            _ => {
                                local.send(Message::error_to(
                                    &pending.address.call(),
                                    INVALID_ARGUMENTS,
                                    "The native recipient returned an undeclared object.",
                                ))?;
                                return Ok(());
                            }
                        };
                        if self.objects.len() >= MAX_RETURNED_OBJECTS {
                            local.send(Message::error_to(
                                &pending.address.call(),
                                LIMITS_EXCEEDED,
                                "This caller holds as many objects as cooperation allows.",
                            ))?;
                            return Ok(());
                        }
                        self.objects.insert(path, object);
                    }
                    if let Some(path) = &pending.destroys {
                        self.objects.remove(path);
                    }
                }
                pending.address.address(&mut message);
                local.send(message)?;
            }
            MessageKind::MethodCall => {
                if message.sender.as_deref() != Some(&self.recipient_owner) {
                    return refuse(
                        remote,
                        &message,
                        UNKNOWN_METHOD,
                        "This callback is not from the native recipient.",
                    );
                }
                let method = self
                    .native
                    .values()
                    .filter_map(|pending| pending.callback.as_ref())
                    .filter(|callback| {
                        message.path.as_deref() == Some(&callback.object_path)
                            && message.interface.as_deref() == Some(&callback.interface)
                    })
                    .flat_map(|callback| &callback.methods)
                    .find(|method| {
                        message.member.as_deref() == Some(&method.member)
                            && signature(&message) == method.input_signature
                    });
                let Some(method) = method else {
                    return refuse(
                        remote,
                        &message,
                        UNKNOWN_METHOD,
                        "This reverse native method is not declared for the active call.",
                    );
                };
                if message.unix_fd_count() != 0 {
                    return refuse(
                        remote,
                        &message,
                        INVALID_ARGUMENTS,
                        "Native callbacks cannot carry descriptors.",
                    );
                }
                let pending = message.expects_reply().then(|| Pending {
                    address: ReturnAddress::of(&message).expect("the callback has a sender"),
                    output_signature: method.output_signature.clone(),
                    callback: None,
                    returns: None,
                    destroys: None,
                });
                message.sender = None;
                message.destination = Some(self.sender.clone());
                let serial = local.send(message)?;
                if serial == 0 {
                    bail!("the local cooperation connection ended");
                }
                if let Some(pending) = pending {
                    self.reverse.insert(serial, pending);
                }
            }
            MessageKind::Signal => {
                if self.declared_signal(&message) {
                    message.sender = None;
                    message.destination = Some(self.sender.clone());
                    if local.send(message)? == 0 {
                        bail!("the local cooperation connection ended");
                    }
                }
            }
        }
        Ok(())
    }

    pub fn reverse_reply(&mut self, remote: &mut Connection, mut message: Message) -> Result<()> {
        if message.sender.as_deref() != Some(&self.sender) {
            return Ok(());
        }
        let Some(serial) = message.reply_serial else {
            return Ok(());
        };
        let Some(pending) = self.reverse.remove(&serial) else {
            return Ok(());
        };
        if !valid_return(&message, &pending.output_signature) {
            remote.send(Message::error_to(
                &pending.address.call(),
                INVALID_ARGUMENTS,
                "The native caller returned an undeclared callback reply.",
            ))?;
        } else {
            pending.address.address(&mut message);
            remote.send(message)?;
        }
        Ok(())
    }

    /// Retiring a pin answers its waiting callers once. A new owner can be
    /// selected for a later call, but never inherits these serial mappings.
    pub fn retire(&mut self, local: &mut Connection) -> Result<()> {
        self.reverse.clear();
        self.objects.clear();
        for (_, pending) in std::mem::take(&mut self.native) {
            local.send(Message::error_to(
                &pending.address.call(),
                DISCONNECTED,
                "The native application connection ended.",
            ))?;
        }
        Ok(())
    }
}

fn valid_return(message: &Message, expected: &str) -> bool {
    message.unix_fd_count() == 0
        && (message.kind == MessageKind::Error || signature(message) == expected)
}

pub fn refuse(connection: &mut Connection, call: &Message, name: &str, reason: &str) -> Result<()> {
    if call.expects_reply() {
        connection.send(Message::error_to(call, name, reason))?;
    }
    Ok(())
}
