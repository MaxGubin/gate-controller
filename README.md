# Gate controller

ESP32-C6 firmware that opens a gate from Home Assistant over MQTT. See the [design](docs/design.md).

**Status:** tested on a board and working. When setting up a new board, follow the
[bring-up steps](docs/design.md#7-bring-up) before connecting the gate opener.

GPIO 2 is active while the gate is commanded open. It needs a 10 kΩ pull-down and a relay module; see
[Hardware](docs/design.md#3-hardware).

## Setup

It uses the Home Assistant and Mosquitto server from `../esp32-server/server`. Create an MQTT user
`gate-controller` there, as described under "Add or change an MQTT user" in that folder's README.

```bash
mkdir -p .scripts
cp scripts/secret_environment.template.sh .scripts/secret_environment.sh   # then fill it in
chmod 600 .scripts/secret_environment.sh                                   # git-ignored
```

A board without settings opens the Wi-Fi network `gate-controller-setup`; enter Wi-Fi and MQTT at
<http://192.168.4.1/>. To change them later, hold BOOT for 5 seconds until the LED turns purple.

## Scripts

| Script | What it does |
|---|---|
| `scripts/test.sh [--host-only]` | Tests and clippy |
| `scripts/run.sh [--erase] [--with-config]` | Build, flash over USB, open the monitor. Use `--erase` on the first flash |
| `scripts/ota.sh [--install] [--no-build] [--with-config]` | Build and offer an update over Wi-Fi. Needs `POOL_SERVER_DIR` or `OTA_DIR` in the secrets file |
