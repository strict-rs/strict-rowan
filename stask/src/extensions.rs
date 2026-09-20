//! Consumer-owned extension registry for `just x <name>` commands.

use template_stask::ExtensionCommandSet;

/// Build this repository's intentionally empty extension registry.
///
/// # Errors
///
/// Returns a typed registration error if the controlled `x` router metadata
/// is invalid.
#[allow(
  clippy::single_call_fn,
  reason = "this documented consumer-owned registry keeps local x extension composition separate from guarded runner execution"
)]
pub fn commands() -> template_stask::Result<ExtensionCommandSet> {
  template_stask::empty_registry("strict-rowan extensions")
}
