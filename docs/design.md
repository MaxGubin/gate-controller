# Gate controller: design

Status: 2026-12-27. Implemented, tested and deployed.

## 1. Goal

An ESP32-C6 that opens a gate from Home Assistant (HA). The gate appears in HA as a widget.
While the gate is commanded open, one GPIO is active; that GPIO drives the
gate opener through a relay.

Not in this version: measuring the real gate position, keypads or remotes, schedules (HA automations
can do those), and any safety function. Obstacle detection stays in the gate opener.

```
HA app ─▶ Home Assistant ─▶ Mosquitto ──Wi-Fi/MQTT──▶ ESP32-C6 ──GPIO──▶ relay ──▶ gate opener
              ▲                                          │
              └───────────── gate/state ◀────────────────┘
```

HA and Mosquitto are the ones already running from `../esp32-server/server`. Nothing is duplicated here.

## 2. Behaviour

| Event | GPIO | Published `gate/state` |
|---|---|---|
| `OPEN` received | saved, then active and **held** | `open` |
| `CLOSE` received | saved, then inactive | `closed` |
| Same command again | unchanged | republished |
| Any other payload | unchanged | nothing; a warning is logged |
| Wi-Fi or MQTT lost | unchanged | broker publishes `offline` within about 30 s (keep-alive 20 s); HA shows *unavailable* |
| Restart, crash or power cut | last saved state, restored before Wi-Fi starts | that state, after reconnecting |
| First boot, or flash erased | inactive | `closed` |

- `gate/state` is what was **commanded**, not where the gate is. If the gate jams, or is moved with
  another remote, HA will be wrong. Fixing that needs a position switch (section 8).
- **The state survives restarts.** It is stored in flash (NVS, namespace `gate`, key `open`), apart from
  the Wi-Fi and MQTT settings. It is written only when it changes, to limit flash wear, and before the pin
  changes, so a power cut in between still ends in the commanded state. If the write fails, the command
  is still carried out, and the error is logged and shown on the LED.
- It is restored without Wi-Fi or MQTT, and in setup mode too.
- **The output still drops briefly while the chip restarts**, because the pin is not driven until the
  firmware runs. An opener may react to that. So a firmware update is refused while the gate is open; if
  the gate is opened during the download, the restart waits until it is closed. Setup mode and
  crashes still restart with the gate open. If the drop turns out to matter, try the ESP-IDF pin hold
  (`gpio_hold_en`) for software restarts. It can't help in a power cut.
- After a power cut, a gate that was open is commanded open again, even if nobody is there.

## 3. Hardware

Same board type as the pool controller:
[ESP32-C6 Super Mini](https://www.espboards.dev/esp32/esp32-c6-super-mini/), 4 MB flash.

| GPIO | Use |
|---|---|
| **2** | Gate output, active high |
| 8 | Status LED (WS2812, on the board) |
| 9 | BOOT button: hold 5 s for setup mode |

Wiring:
- The GPIO drives a relay coil or the opener directly. Uses an opto-isolated relay module or a
  transistor with a flyback diode, and wire the relay's dry contact to the opener's input.
- Before connecting the opener, power-cycle and reset the board several times and check that the
  relay never clicks while the saved state is closed. Repeat with it open and measure how long it drops.

## 4. MQTT

| Topic | Direction | Payload | Retained |
|---|---|---|---|
| `gate/availability` | ESP → HA | `online` / `offline` (last will) | yes |
| `gate/state` | ESP → HA | `open` / `closed` | yes |
| `gate/set` | HA → ESP | `OPEN` / `CLOSE` | **no** |
| `gate/ota/available`, `gate/ota/install`, `gate/ota/state` | | | |

The gate is a `cover` with device class `gate`. Discovery message, retained, on
`homeassistant/cover/gate_controller/gate/config`:

```json
{
  "name": "Gate",
  "unique_id": "gate_controller_gate",
  "device_class": "gate",
  "command_topic": "gate/set",
  "payload_open": "OPEN",
  "payload_close": "CLOSE",
  "payload_stop": null,
  "state_topic": "gate/state",
  "state_open": "open",
  "state_closed": "closed",
  "availability_topic": "gate/availability",
  "device": { "identifiers": ["gate_controller"], "name": "Gate Controller", "manufacturer": "DIY", "model": "ESP32-C6 gate controller" }
}
```

`payload_stop: null` removes the Stop button, since the output has no stop. The device also has the
`update` entity for firmware updates.

## 5. Security

A wrong command here opens the property, so this needs more care than the pool.

- **Old commands must not run.** The client uses a clean session, so the broker does not queue
  commands while the ESP is offline. A command published *retained* by mistake would still arrive on
  every reconnect, and `esp-idf-svc` does not expose the retain flag. The firmware therefore ignores
  `gate/set` for 2 s after subscribing.
- **Broker access is gate access.** Give the board its own MQTT user, `gate-controller`. Mosquitto
  currently has no access list, so every MQTT user, including the pool controller, can publish
  `gate/set` and `gate/ota/*`. Recommended: add an ACL to the shared server so that only
  `homeassistant` can write `gate/set`, and only it and the user running `ota.sh` can write `gate/ota/*`.
- MQTT on port 1883 is not encrypted. Keep it on the LAN and never forward the port. `mqtts://` works.
- Settings in flash are not encrypted. Mount the board inside the gate's locked area or indoors.
- Set `SETUP_AP_PW`; the default setup password is in this repository.

## 6. Firmware

| Module | Job |
|---|---|
| `gate.rs` (new) | Owns the pin and the saved state. `OPEN`/`CLOSE` parsing, restore at boot |
| `main.rs` | Restore the gate output first, then settings, Wi-Fi, MQTT. Main loop: commands, state, OTA |
| `mqtt.rs` | Topics, discovery, last will |
| `settings.rs`, `setup_portal.rs`, `setup_button.rs` | Settings in flash; setup page on Wi-Fi `gate-controller-setup` |
| `ota.rs` | Firmware updates with rollback |
| `status_led.rs` | Red: Wi-Fi or MQTT down, or a failed command. Blue: installing an update. Green: OK. Purple: setup |
| `crates/provisioning` | Settings validation and setup page, tested on the PC |

The MQTT thread parses a command and sends it to the main loop over a channel. The main loop is the
only one that touches the pin, and publishes the new state after the pin has changed. As in the pool
controller, nothing publishes from the MQTT event thread, because that can deadlock.

## 7. Bring-up

For a new board:

1. Build from a git checkout, not a copy without `.git`. The firmware version comes from the git commit;
   without it every build has the same version, and updates are refused as already installed.
2. Flash with `scripts/run.sh --erase` and enter the settings on the setup page.
3. Test with an LED on GPIO 2: open, close, reset and power cut in both states, broker restart, Wi-Fi
   loss, a retained `gate/set`, an update (also while open) and a rollback.
4. Check the status LED colours. In `status_led.rs`, red and green are encoded as RGB but purple as GRB,
   so one of them is wrong on any given LED.
5. Connect the relay and repeat the restart tests, then connect the opener.

## 8. Decisions and open questions

Decided (2026-12-26):
- The output is held while the gate is open, not pulsed. The opener must have an input that accepts a
  held contact.
- The last state is restored after a restart.
- One gate, on the same board type as the pool controller. The output is GPIO 2.

Open:

1. **Position switch?** A magnetic contact on a second GPIO would let HA show the real position.
2. **Close automatically** after some time? If so, in the firmware (works without Wi-Fi) or in HA?
