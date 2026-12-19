use super::*;
pub(crate) use seeddesk_mutator_test_jobs::view::*;

/// Test Jobs' share of the row it has with Harness wishlist, the trailing
/// half, or the whole row while Maintainer Mode is off and Harness wishlist is
/// not there.
pub(crate) fn test_jobs_button_area(sidebar: i32, maintainer: bool) -> Area {
    let row = wishlist_row_area(sidebar, maintainer);
    if maintainer {
        sidebar_row_halves(row)[1]
    } else {
        row
    }
}

#[cfg(test)]
mod tests;
