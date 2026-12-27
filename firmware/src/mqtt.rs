//! MQTT topics, broker configuration and Home Assistant discovery.
//!
//! The controller talks to the Mosquitto broker that Home Assistant also uses. On every
//! (re)connect it announces itself via MQTT Discovery, so Home Assistant creates the entities
//! automatically. See `docs/design.md`.

use std::{sync::Mutex, time::Duration};

use esp_idf_svc::mqtt::client::{EspMqttClient, LwtConfiguration, MqttClientConfiguration, QoS};
use log::*;
use provisioning::Settings;

use crate::{gate, ota};

pub const TOPIC_AVAILABILITY: &str = "gate/availability";
/// Commanded state, retained: `open` or `closed`.
pub const TOPIC_STATE: &str = "gate/state";
/// Commands: `OPEN` or `CLOSE`, never retained.
pub const TOPIC_SET: &str = "gate/set";

/// The broker publishes "offline" after 1.5 times this without hearing from us. The default of 120 s
/// would let Home Assistant show a lost controller as available for minutes.
const KEEP_ALIVE: Duration = Duration::from_secs(20);

const PAYLOAD_ONLINE: &[u8] = b"online";
const PAYLOAD_OFFLINE: &[u8] = b"offline";

/// Builds the client configuration. TLS (with the ESP-IDF CA bundle) is only enabled for
/// `mqtts://` URLs; a local `mqtt://` broker is used without TLS.
pub fn client_configuration<'a>(
  settings: &'a Settings,
  client_id: &'a str,
) -> MqttClientConfiguration<'a> {
  let use_tls = settings.mqtt_url.starts_with("mqtts://");
  MqttClientConfiguration {
    client_id: Some(client_id),
    username: some_unless_empty(&settings.mqtt_user),
    password: some_unless_empty(&settings.mqtt_password),
    // The broker must not queue commands while we are away: the gate would move much later.
    disable_clean_session: false,
    keep_alive_interval: Some(KEEP_ALIVE),
    // If the controller drops off, the broker publishes "offline" so Home Assistant marks the
    // entities unavailable instead of showing stale values.
    lwt: Some(LwtConfiguration {
      topic: TOPIC_AVAILABILITY,
      payload: PAYLOAD_OFFLINE,
      qos: QoS::AtLeastOnce,
      retain: true,
    }),
    crt_bundle_attach: if use_tls { Some(esp_idf_svc::sys::esp_crt_bundle_attach) } else { None },
    ..Default::default()
  }
}

fn some_unless_empty(s: &str) -> Option<&str> {
  (!s.is_empty()).then_some(s)
}

const DEVICE: &str = concat!(
  r#""device":{"identifiers":["gate_controller"],"name":"Gate Controller","manufacturer":"DIY","model":"ESP32-C6 gate controller","sw_version":""#,
  env!("FIRMWARE_VERSION"),
  r#""}"#
);

/// Home Assistant discovery messages: (config topic, JSON payload).
fn discovery_messages() -> [(&'static str, String); 2] {
  [
    (
      "homeassistant/cover/gate_controller/gate/config",
      // No stop button: the output has only two states.
      format!(
        r#"{{"name":"Gate","unique_id":"gate_controller_gate","device_class":"gate","command_topic":"{TOPIC_SET}","payload_open":"OPEN","payload_close":"CLOSE","payload_stop":null,"state_topic":"{TOPIC_STATE}","state_open":"open","state_closed":"closed","availability_topic":"{TOPIC_AVAILABILITY}",{DEVICE}}}"#
      ),
    ),
    (
      // Firmware update entity; see ota.rs.
      "homeassistant/update/gate_controller/firmware/config",
      format!(
        r#"{{"name":"Firmware","unique_id":"gate_controller_firmware","device_class":"firmware","entity_category":"config","state_topic":"{}","command_topic":"{}","payload_install":"{}","availability_topic":"{TOPIC_AVAILABILITY}",{DEVICE}}}"#,
        ota::TOPIC_STATE,
        ota::TOPIC_INSTALL,
        ota::PAYLOAD_INSTALL
      ),
    ),
  ]
}

fn state_payload() -> &'static str {
  if gate::is_open() { "open" } else { "closed" }
}

/// Publishes the gate's commanded state.
pub fn publish_state(client: &Mutex<EspMqttClient<'static>>) {
  publish(client, TOPIC_STATE, true, state_payload());
}

/// Publishes `payload` (retained if `retain`), logging failures.
pub fn publish(client: &Mutex<EspMqttClient<'static>>, topic: &str, retain: bool, payload: &str) {
  let result = match client.lock() {
    Ok(mut c) => c.publish(topic, QoS::AtLeastOnce, retain, payload.as_bytes()).map(|_| ()),
    Err(_) => {
      error!("MQTT client mutex poisoned; dropping publish to {}", topic);
      return;
    }
  };
  if let Err(err) = result {
    error!("Failed to publish to {}: {:?}", topic, err);
  }
}

/// Runs after every (re)connect: subscribes to command topics, publishes discovery configs and the
/// state, and marks the controller online.
pub fn on_connected(client: &mut EspMqttClient<'static>) {
  for topic in [TOPIC_SET, ota::TOPIC_AVAILABLE, ota::TOPIC_INSTALL] {
    if let Err(err) = client.subscribe(topic, QoS::AtLeastOnce) {
      error!("Failed to subscribe to {}: {:?}", topic, err);
    }
  }

  for (topic, payload) in discovery_messages() {
    if let Err(err) = client.publish(topic, QoS::AtLeastOnce, true, payload.as_bytes()) {
      error!("Failed to publish discovery config {}: {:?}", topic, err);
    }
  }

  for (topic, payload) in
    [(TOPIC_STATE, state_payload().as_bytes()), (TOPIC_AVAILABILITY, PAYLOAD_ONLINE)]
  {
    if let Err(err) = client.publish(topic, QoS::AtLeastOnce, true, payload) {
      error!("Failed to publish to {}: {:?}", topic, err);
    }
  }
  ota::mark_state_dirty();
  info!("Subscriptions, discovery and state published.");
}
