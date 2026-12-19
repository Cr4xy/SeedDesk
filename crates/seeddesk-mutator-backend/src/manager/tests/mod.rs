use super::*;
use crate::tests_prelude::*;
use seeddesk_workflow::merge_manager_protocol::{
    ManagerAction, ManagerRequest, ManagerResponse, MAX_MERGE_MANAGER_MESSAGE_BYTES,
    MERGE_MANAGER_CAPACITY_ERROR_MESSAGE,
};
use std::{io::Read, mem};

mod actions;
mod delivery;
mod detail;
mod lifecycle;
mod model_history;
mod model_projection;
mod prepared;
mod presentation;
mod retention_allocation;
mod transport;
