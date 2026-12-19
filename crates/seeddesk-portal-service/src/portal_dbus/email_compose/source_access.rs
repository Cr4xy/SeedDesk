//! Incoming descriptors are capabilities. Readable regular descriptors retain
//! their original object, including deleted files; O_PATH is only a pathname
//! capability and needs a separate original-view or document read admission.
use super::{attachments::Error, service::Owner};
use crate::portal_documents::{self, open_resource::OpenResource, CallerAccess, DocumentEndpoint};
use seeddesk_core::service_principal::DesktopServicePrincipal;
use std::os::fd::{AsRawFd, OwnedFd};

pub struct Admission {
    grants: Vec<OpenResource>,
}
impl Admission {
    pub fn new(
        owner: &Owner,
        endpoint: Option<&DocumentEndpoint>,
        principal: Option<&DesktopServicePrincipal>,
        files: Vec<OwnedFd>,
    ) -> Result<(Self, Vec<OwnedFd>), Error> {
        let mut admission = Self { grants: Vec::new() };
        let mut readable = Vec::with_capacity(files.len());
        for descriptor in files {
            owner.revalidate().map_err(|_| Error::Changed)?;
            // SAFETY: F_GETFL only reads this live received descriptor.
            let flags = unsafe { libc::fcntl(descriptor.as_raw_fd(), libc::F_GETFL) };
            if flags < 0 || flags & libc::O_ACCMODE == libc::O_WRONLY {
                return Err(Error::Unreadable);
            }
            if flags & libc::O_PATH == 0 {
                readable.push(descriptor);
                continue;
            }
            let caller = portal_documents::classify_caller(owner.process().pid)
                .map_err(|_| Error::Unreadable)?;
            match caller {
                // Bus credentials identify a process, not the sending
                // thread's stacked read restrictions. Even the same process
                // can contain sibling threads in distinct Landlock domains.
                CallerAccess::Native { .. } => return Err(Error::Unreadable),
                CallerAccess::Flatpak {
                    pid,
                    start_ticks,
                    ref application_id,
                } if pid == owner.process().pid
                    && start_ticks == owner.process().start_ticks
                    && matches!(principal,Some(DesktopServicePrincipal::Flatpak { application_id: expected }) if expected == application_id) =>
                    {}
                _ => return Err(Error::Unreadable),
            }
            let grant = portal_documents::open_resource::resolve(
                endpoint,
                owner.process().pid,
                descriptor,
                false,
            )
            .map_err(|_| Error::Unreadable)?;
            if let CallerAccess::Flatpak { application_id, .. } = caller {
                if grant.source_document_application() != Some(application_id.as_str()) {
                    return Err(Error::Unreadable);
                }
            }
            let descriptor = grant.read_descriptor().map_err(|_| Error::Unreadable)?;
            admission.grants.push(grant);
            readable.push(descriptor);
        }
        admission.revalidate(owner)?;
        Ok((admission, readable))
    }
    pub fn revalidate(&self, owner: &Owner) -> Result<(), Error> {
        owner.revalidate().map_err(|_| Error::Changed)?;
        for grant in &self.grants {
            grant.revalidate().map_err(|_| Error::Changed)?;
        }
        Ok(())
    }
}
#[cfg(test)]
#[path = "source_access_tests.rs"]
mod tests;
