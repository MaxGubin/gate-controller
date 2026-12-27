use esp_idf_svc::{
  eventloop::EspSystemEventLoop,
  hal::{
    gpio::{Gpio8, Gpio9},
    modem::Modem,
    peripherals::Peripherals,
    reset,
  },
  mqtt::client::{EspMqttClient, EventPayload},
  nvs::EspDefaultNvsPartition,
  wifi::{ClientConfiguration, Configuration, EspWifi},
};
use log::*;
use std::{
  convert::Infallible,
  sync::{Arc, Mutex, mpsc},
  time::{Duration, Instant},
};

pub mod gate;
pub mod mqtt;
pub mod ota;
pub mod settings;
pub mod setup_button;
pub mod setup_portal;
pub mod status_led;

use gate::{Command, Gate};
use settings::SettingsStore;

/// How long to wait for a Wi-Fi connection at boot before asking for it again.
const WIFI_RETRY: Duration = Duration::from_secs(15);
/// Gate commands are ignored for this long after subscribing. A command that was published
/// *retained* by mistake arrives right then, on every reconnect, and must not move the gate.
const IGNORE_AFTER_SUBSCRIBE: Duration = Duration::from_secs(2);
/// Wait before restarting after a fatal error.
const RESTART_DELAY: Duration = Duration::from_secs(30);

type AnyError = Box<dyn std::error::Error>;

fn main() {
  esp_idf_svc::sys::link_patches();
  esp_idf_svc::log::EspLogger::initialize_default();
  log::set_max_level(log::LevelFilter::Info);

  // Owned here, so that the output keeps its state during the wait below: dropping `Gate` would
  // release the pin.
  let mut gate = None;
  let Err(err) = start(&mut gate);
  error!("Fatal error: {}; restarting in {}s", err, RESTART_DELAY.as_secs());
  std::thread::sleep(RESTART_DELAY);
  reset::restart()
}

/// Restores the gate output into `gate`, then runs the controller. Returns only on an error.
fn start(gate: &mut Option<Gate>) -> Result<Infallible, AnyError> {
  let peripherals = Peripherals::take()?;
  let nvs = EspDefaultNvsPartition::take()?;
  // First of all. GPIO2 has a 10k pull-down on the board side, which keeps the relay off until here.
  let gate = gate.insert(Gate::restore(peripherals.pins.gpio2, nvs.clone())?);

  // Arms the rollback timer if this is a new, unconfirmed image; see ota.rs.
  ota::check_boot();

  run(gate, nvs, peripherals.modem, peripherals.pins.gpio8, peripherals.pins.gpio9)
}

fn run(
  gate: &mut Gate,
  nvs: EspDefaultNvsPartition,
  modem: Modem<'static>,
  led: Gpio8<'static>,
  button: Gpio9<'static>,
) -> Result<Infallible, AnyError> {
  // Red until Wi-Fi and MQTT are up; see status_led.rs.
  status_led::spawn(led);
  let sys_loop = EspSystemEventLoop::take()?;

  // Settings from flash. Without any, or if asked for with the BOOT button, run the setup page
  // instead of the controller; it ends in a restart.
  let store = SettingsStore::open(nvs.clone())?;
  let setup_requested = store.take_setup_request();
  let settings = match store.load() {
    Some(settings) if !setup_requested => settings,
    saved => setup_portal::run(modem, sys_loop, nvs, store, saved),
  };
  info!("{:?}", settings);
  setup_button::spawn(button, store);

  // 1. Wi-Fi
  info!("Connecting to Wi-Fi SSID: {}", settings.wifi_ssid);
  let mut wifi = EspWifi::new(modem, sys_loop, Some(nvs))?;
  wifi.set_configuration(&Configuration::Client(ClientConfiguration {
    // `Settings::validate` checked that these fit.
    ssid: settings.wifi_ssid.as_str().try_into().unwrap(),
    password: settings.wifi_password.as_str().try_into().unwrap(),
    auth_method: settings::wifi_auth(&settings.wifi_password),
    ..Default::default()
  }))?;

  // DHCP hostname
  use esp_idf_svc::handle::RawHandle;
  let netif_handle = wifi.sta_netif().handle();
  // SAFETY: plain FFI call with a valid handle and a NUL-terminated string.
  let err =
    unsafe { esp_idf_svc::sys::esp_netif_set_hostname(netif_handle, c"gate-controller".as_ptr()) };
  if err != 0 {
    warn!("Failed to set DHCP hostname: {}", err);
  }

  wifi.start()?;
  wifi.connect()?;

  info!("Waiting for Wi-Fi DHCP IP...");
  // The router may be down, e.g. still starting after a power cut, so keep trying.
  let mut last_attempt = Instant::now();
  while !wifi.is_connected()? || wifi.sta_netif().get_ip_info()?.ip.is_unspecified() {
    std::thread::sleep(Duration::from_millis(500));
    if last_attempt.elapsed() >= WIFI_RETRY {
      last_attempt = Instant::now();
      if !wifi.is_connected()? {
        warn!("Wi-Fi not connected; trying again");
        if let Err(err) = wifi.connect() {
          error!("Failed to start the Wi-Fi connection: {:?}", err);
        }
      }
    }
  }
  info!("Wi-Fi Connected! IP: {:?}", wifi.sta_netif().get_ip_info()?);
  status_led::set_wifi(true);

  // Unique MQTT client id: a second client with the same id would keep kicking this one off.
  let mac = wifi.sta_netif().get_mac()?;
  let client_id = format!("gate-controller-{:02x}{:02x}{:02x}", mac[3], mac[4], mac[5]);

  // Background thread that reconnects Wi-Fi if needed.
  std::thread::spawn(move || {
    loop {
      std::thread::sleep(Duration::from_secs(5));
      match wifi.is_connected() {
        Ok(false) => {
          status_led::set_wifi(false);
          warn!("Wi-Fi disconnected! Attempting to reconnect...");
          if let Err(err) = wifi.connect() {
            error!("Failed to trigger Wi-Fi reconnection: {:?}", err);
          }
        }
        Ok(true) => status_led::set_wifi(true),
        Err(err) => error!("Error checking Wi-Fi status: {:?}", err),
      }
    }
  });

  // 2. MQTT
  info!(
    "Connecting to MQTT broker {} as {} (client id {})",
    settings.mqtt_url, settings.mqtt_user, client_id
  );
  let mqtt_config = mqtt::client_configuration(&settings, &client_id);
  let (client, mut connection) = EspMqttClient::new(&settings.mqtt_url, &mqtt_config)?;
  let client = Arc::new(Mutex::new(client));
  let client_clone = client.clone();
  let (cmd_tx, cmd_rx) = mpsc::channel::<Command>();

  // Background thread for MQTT connection events and incoming messages.
  std::thread::spawn(move || {
    let client = client_clone;
    // When the broker last confirmed a subscription; `None` while not subscribed.
    let mut subscribed: Option<Instant> = None;
    loop {
      match connection.next() {
        Ok(event) => match event.payload() {
          EventPayload::Connected(_) => {
            subscribed = None;
            status_led::set_mqtt(true);
            info!("MQTT connected");
            // Done off this thread: the client calls block until the event loop (this thread)
            // processes their events, so calling them here could deadlock.
            let client_setup = client.clone();
            std::thread::spawn(move || mqtt::on_connected(&mut client_setup.lock().unwrap()));
          }
          EventPayload::Disconnected => {
            subscribed = None;
            status_led::set_mqtt(false);
            warn!("MQTT disconnected from broker!");
          }
          EventPayload::Subscribed(_) => subscribed = Some(Instant::now()),
          EventPayload::Received { topic, data, .. } => match topic.unwrap_or("") {
            ota::TOPIC_AVAILABLE => ota::on_available(data),
            ota::TOPIC_INSTALL => ota::on_install(data),
            mqtt::TOPIC_SET => {
              if subscribed.is_none_or(|t| t.elapsed() < IGNORE_AFTER_SUBSCRIBE) {
                warn!("Ignoring a gate command right after connecting; it may be an old one");
                continue;
              }
              match Command::parse(data) {
                Some(command) => {
                  info!("Received gate command: {:?}", command);
                  if cmd_tx.send(command).is_err() {
                    error!("The main loop is not running; command dropped");
                  }
                }
                None => {
                  warn!(
                    "Ignoring invalid payload on '{}' (expected OPEN or CLOSE)",
                    mqtt::TOPIC_SET
                  )
                }
              }
            }
            other => warn!("Ignoring a message on '{}'", other),
          },
          _ => {}
        },
        Err(err) => {
          status_led::set_mqtt(false);
          error!("MQTT connection next() returned error: {:?}. Retrying in 2 seconds...", err);
          std::thread::sleep(Duration::from_secs(2));
        }
      }
    }
  });

  // 3. Main loop: the only place that changes the output.
  info!("Gate controller running.");
  loop {
    match cmd_rx.recv_timeout(Duration::from_secs(1)) {
      Ok(command) => {
        if let Err(err) = gate.apply(command) {
          error!("Gate command {:?} failed: {:?}", command, err);
          status_led::command_failed();
        }
        mqtt::publish_state(&client);
      }
      Err(mpsc::RecvTimeoutError::Timeout) => {}
      Err(mpsc::RecvTimeoutError::Disconnected) => return Err("the MQTT thread stopped".into()),
    }
    ota::tick(status_led::mqtt_connected());
    if let Some(payload) = ota::take_state_json() {
      info!("Publishing OTA state: {}", payload);
      mqtt::publish(&client, ota::TOPIC_STATE, true, &payload);
    }
  }
}
