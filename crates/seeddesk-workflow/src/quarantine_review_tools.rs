//! The tools SeedDesk's own MCP server has for a Quarantine reviewer, by
//! exact name. Every lock that lets a reviewer call the server names these
//! and no pattern, so a tool the server gains later stays refused until it
//! is listed here.

/// Reads a text file by line range.
pub const READ_FILE: &str = "review_read_file";
/// Lists one folder.
pub const LIST_FOLDER: &str = "review_list_folder";
/// Finds plain text in files.
pub const SEARCH_TEXT: &str = "review_search_text";

/// The read-only file tools, which the bridge answers itself inside the
/// reviewer's sandbox.
pub const FILE_TOOLS: [&str; 3] = [READ_FILE, LIST_FOLDER, SEARCH_TEXT];

/// Every tool of the server a reviewer may call. `mark_done` is the only one
/// that reaches the host.
pub const BRIDGE_TOOLS: [&str; 4] = ["mark_done", READ_FILE, LIST_FOLDER, SEARCH_TEXT];
