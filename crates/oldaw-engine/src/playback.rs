//! The playback half (placeholder).
//!
//! The record path is complete without it; virtual-soundcheck playback is built
//! next to the capture half and, like it, shares nothing with the other half but
//! atomics. Until then an opened output stream plays silence, so that a device can
//! already be opened with its outputs and the output meters exist.

use crate::backend::OutputCallback;
use oldaw_core::meter::MeterBank;
use std::sync::Arc;

/// The output callback used while no playback engine exists: silence.
///
/// Real-time safe: fills the block and bumps one atomic.
pub(crate) fn silence_callback(meters: Arc<MeterBank>) -> OutputCallback {
    Box::new(move |out: &mut [f32]| {
        out.fill(0.0);
        meters.end_block();
    })
}
