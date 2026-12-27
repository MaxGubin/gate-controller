//! The gate output: one GPIO, held active while the gate is commanded open.
//!
//! The commanded state is saved in flash and restored at boot, before Wi-Fi or anything else that
//! can block or fail. It is what was asked for, not where the gate really is. See `docs/design.md`.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use esp_idf_svc::{
  hal::gpio::{Level, Output, OutputPin, PinDriver},
  nvs::{EspDefaultNvsPartition, EspNvs, NvsDefault},
  sys::{self, EspError},
};
use log::*;

/// Output level while the gate is open. Change it for a relay module that switches on at low
/// level, and use a pull-up instead of the pull-down then.
const OPEN_LEVEL: Level = Level::High;

/// Shared with the settings (settings.rs), under a different key.
const NAMESPACE: &str = "gate";
/// 1 while the gate is commanded open.
const KEY_OPEN: &str = "open";

/// Copy of [`Gate`]'s state for the other threads. Only `Gate` writes it.
static OPEN: AtomicBool = AtomicBool::new(false);

/// Whether the gate is commanded open.
pub fn is_open() -> bool {
  OPEN.load(Relaxed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
  Open,
  Close,
}

impl Command {
  /// Parses a `gate/set` payload. Anything else is refused, not treated as "close".
  pub fn parse(payload: &[u8]) -> Option<Command> {
    match payload {
      b"OPEN" => Some(Command::Open),
      b"CLOSE" => Some(Command::Close),
      _ => None,
    }
  }
}

/// Owns the pin. Dropping it releases the output, so keep it until the restart.
pub struct Gate {
  pin: PinDriver<'static, Output>,
  nvs: EspNvs<NvsDefault>,
  /// What flash holds, to write it only on a change. `None` if unknown.
  saved: Option<bool>,
}

impl Gate {
  /// Takes over the pin and puts it in the saved state: closed if nothing was saved.
  pub fn restore(
    pin: impl OutputPin + 'static,
    partition: EspDefaultNvsPartition,
  ) -> Result<Gate, EspError> {
    let nvs = EspNvs::new(partition, NAMESPACE, true)?;
    let saved = match nvs.get_u8(KEY_OPEN) {
      Ok(value) => Some(value == Some(1)),
      Err(err) => {
        error!("Can't read the saved gate state: {:?}; starting closed", err);
        None
      }
    };
    let open = saved.unwrap_or(false);

    // Set the level before the pin becomes an output, so it doesn't start with the wrong one.
    // SAFETY: plain FFI call; the pin is an output pin that we own.
    sys::esp!(unsafe { sys::gpio_set_level(pin.pin() as _, level(open) as _) })?;
    let mut pin = PinDriver::output(pin)?;
    pin.set_level(level(open))?;
    OPEN.store(open, Relaxed);
    info!("Gate restored: {}", if open { "open" } else { "closed" });
    Ok(Gate { pin, nvs, saved })
  }

  /// Carries out a command. An error means it was not fully carried out: either the output didn't
  /// change, or it did but the state could not be saved for the next restart.
  pub fn apply(&mut self, command: Command) -> Result<(), EspError> {
    let open = command == Command::Open;
    // Saved first, so a power cut in between still ends in the commanded state.
    let save = if self.saved == Some(open) {
      Ok(())
    } else {
      let result = self.nvs.set_u8(KEY_OPEN, open as u8);
      self.saved = result.is_ok().then_some(open);
      result
    };
    self.pin.set_level(level(open))?;
    OPEN.store(open, Relaxed);
    info!("Gate output: {}", if open { "open" } else { "closed" });
    save
  }
}

fn level(open: bool) -> Level {
  if open { OPEN_LEVEL } else { !OPEN_LEVEL }
}
