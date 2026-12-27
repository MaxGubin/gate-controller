# Template for .scripts/secret_environment.sh, the only file in .scripts/ (git-ignored).
#   mkdir -p .scripts && cp scripts/secret_environment.template.sh .scripts/secret_environment.sh
# then fill in the values. The scripts in scripts/ load it. The controller keeps its own copy of
# the settings: change them there on its setup page (see README.md). These values only
# reach a controller without settings, from an image built --with-config.

# Wi-Fi the controller joins (WPA2 personal).
WIFI_SSID="my-network"
WIFI_PW="my-wifi-password"

# MQTT broker (Mosquitto from ../esp32-server/server) and the controller's login there
# (the `gate-controller` user; create it as described in README.md).
MQTT_URL="mqtt://192.168.1.10:1883"
MQTT_USER="gate-controller"
MQTT_PW="my-mqtt-password"

# Optional: password of the controller's setup network (8 to 63 characters; default "gate-setup").
# This one is always compiled in.
# SETUP_AP_PW="my-setup-password"

# For scripts/ota.sh: the data folder of the shared Home Assistant server (../esp32-server/server),
# as an absolute path on the machine it runs on.
# POOL_SERVER_DIR="/home/me/pool-server"
