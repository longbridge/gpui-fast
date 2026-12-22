//! What a frame drawn while a test flushes its effects dropped is released
//! before the flush ends, as the update a platform frame is drawn in releases
//! it. Upstream leaves it to the next flush, so a removed focused element kept
//! the window focused until then.

use crate::App;

/// Releases the entities and focus handles the frames just drawn dropped.
pub(crate) fn release_dropped(cx: &mut App, release: impl FnOnce(&mut App)) {
    release(cx);
}
