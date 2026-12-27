//! Status LED: the WS2812 RGB LED on GPIO8.
//!
//! | Colour | Meaning |
//! |---|---|
//! | Red | Error: Wi-Fi down, MQTT disconnected, or a gate command or firmware update failed in the last 10 s |
//! | Blue | Installing a firmware update |
//! | Green | Everything OK |
//! | Purple | Setup mode (setup_portal.rs), or BOOT was held long enough: let go to enter it |
//!
//! Purple wins over everything, red over blue, blue over green. Other threads only flip atomics through the functions
//! below; a small thread owns the RMT channel and repaints the LED every 100 ms.

use std::{
  sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
  time::Duration,
};

use esp_idf_svc::{
  hal::{
    gpio::OutputPin,
    rmt::{
      PinState, Symbol, TxChannelDriver,
      config::{TransmitConfig, TxChannelConfig},
      encoder::CopyEncoder,
    },
    units::Hertz,
  },
  sys::{self, EspError},
};
use log::*;

/// How long a failed command keeps the LED red.
const ERROR_HOLD_MS: u32 = 10_000;
/// Channel level 0..=255. WS2812s are very bright; 24 is plenty indoors.
const BRIGHTNESS: u8 = 24;
/// Full repaint even without a change, in case the LED glitched.
const REFRESH_MS: u32 = 5_000;

// Times are 32-bit milliseconds (the C6 has no 64-bit atomics); they wrap after ~49 days, so
// they're only compared through `elapsed` / `before`, which handle the wrap.
static WIFI_OK: AtomicBool = AtomicBool::new(false);
static MQTT_OK: AtomicBool = AtomicBool::new(false);
static UPDATING: AtomicBool = AtomicBool::new(false);
static SETUP: AtomicBool = AtomicBool::new(false);
static ERROR_UNTIL_MS: AtomicU32 = AtomicU32::new(0);

fn now_ms() -> u32 {
  // SAFETY: plain FFI call; microseconds since boot.
  (unsafe { sys::esp_timer_get_time() } / 1000) as u32
}

/// Milliseconds from `since` to `now`, across a wrap.
fn elapsed(now: u32, since: u32) -> u32 {
  now.wrapping_sub(since)
}

/// True if `now` is before `deadline` (deadlines are always < 2^31 ms ahead).
fn before(now: u32, deadline: u32) -> bool {
  (deadline.wrapping_sub(now) as i32) > 0
}

/// Wi-Fi connection state.
pub fn set_wifi(ok: bool) {
  WIFI_OK.store(ok, Relaxed);
}

/// The controller is in setup mode, or about to restart into it.
pub fn set_setup() {
  SETUP.store(true, Relaxed);
}

/// MQTT connection state.
pub fn set_mqtt(ok: bool) {
  MQTT_OK.store(ok, Relaxed);
}

/// Whether MQTT is connected.
pub fn mqtt_connected() -> bool {
  MQTT_OK.load(Relaxed)
}

/// Whether a firmware update is being installed.
pub fn set_updating(updating: bool) {
  UPDATING.store(updating, Relaxed);
}

/// A gate command or a firmware update failed: red for [`ERROR_HOLD_MS`].
pub fn command_failed() {
  ERROR_UNTIL_MS.store(now_ms().wrapping_add(ERROR_HOLD_MS), Relaxed);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Color {
  Red,
  Green,
  Blue,
  Purple,
}

impl Color {
  /// (red, green, blue): the byte order of this board's LED. Many WS2812s use green, red, blue.
  fn rgb(self) -> [u8; 3] {
    match self {
      Color::Red => [BRIGHTNESS, 0, 0],
      Color::Green => [0, BRIGHTNESS, 0],
      Color::Blue => [0, 0, BRIGHTNESS],
      Color::Purple => [BRIGHTNESS, 0, BRIGHTNESS],
    }
  }
}

/// The colour to show now, and why (for the log).
fn current(now: u32) -> (Color, &'static str) {
  if SETUP.load(Relaxed) {
    (Color::Purple, "setup mode")
  } else if !WIFI_OK.load(Relaxed) {
    (Color::Red, "Wi-Fi down")
  } else if !MQTT_OK.load(Relaxed) {
    (Color::Red, "MQTT disconnected")
  } else if before(now, ERROR_UNTIL_MS.load(Relaxed)) {
    (Color::Red, "command failed")
  } else if UPDATING.load(Relaxed) {
    (Color::Blue, "updating")
  } else {
    (Color::Green, "ok")
  }
}

/// WS2812 timing at 10 MHz (1 tick = 100 ns), from the datasheet.
const RESOLUTION: Hertz = Hertz(10_000_000);

struct Ws2812 {
  channel: TxChannelDriver<'static>,
  encoder: CopyEncoder,
  zero: Symbol,
  one: Symbol,
}

impl Ws2812 {
  fn new(pin: impl OutputPin + 'static) -> Result<Self, EspError> {
    let channel =
      TxChannelDriver::new(pin, &TxChannelConfig { resolution: RESOLUTION, ..Default::default() })?;
    let ns = Duration::from_nanos;
    Ok(Ws2812 {
      channel,
      encoder: CopyEncoder::new()?,
      zero: Symbol::new_with(RESOLUTION, PinState::High, ns(350), PinState::Low, ns(800))?,
      one: Symbol::new_with(RESOLUTION, PinState::High, ns(700), PinState::Low, ns(600))?,
    })
  }

  fn show(&mut self, color: Color) -> Result<(), EspError> {
    let mut symbols = [self.zero; 24];
    for (i, byte) in color.rgb().into_iter().enumerate() {
      for bit in 0..8 {
        if byte & (0x80 >> bit) != 0 {
          symbols[i * 8 + bit] = self.one;
        }
      }
    }
    // The line idles low afterwards, which is the WS2812 latch/reset.
    self.channel.send_and_wait(&mut self.encoder, &symbols, &TransmitConfig::default())
  }
}

/// Starts the LED thread. Call early: the LED is red until Wi-Fi and MQTT are up.
pub fn spawn(pin: impl OutputPin + Send + 'static) {
  // The RMT driver is created on the LED thread: its encoder handle isn't `Send`.
  let spawned =
    std::thread::Builder::new().name("status-led".into()).stack_size(4096).spawn(move || run(pin));
  if let Err(err) = spawned {
    error!("Failed to spawn the status LED thread: {:?}", err);
  }
}

fn run(pin: impl OutputPin + 'static) {
  let mut led = match Ws2812::new(pin) {
    Ok(led) => led,
    Err(err) => {
      error!("Status LED unavailable: {:?}", err);
      return;
    }
  };
  let mut shown: Option<Color> = None;
  let mut last_paint = 0u32;
  loop {
    let now = now_ms();
    let (color, why) = current(now);
    if shown != Some(color) || elapsed(now, last_paint) >= REFRESH_MS {
      if shown != Some(color) {
        info!("Status LED: {:?} ({})", color, why);
      }
      match led.show(color) {
        Ok(()) => {
          shown = Some(color);
          last_paint = now;
        }
        Err(err) => warn!("Status LED write failed: {:?}", err),
      }
    }
    std::thread::sleep(Duration::from_millis(100));
  }
}
