#!/bin/sh
# herdr runs plugin commands from the plugin directory, where [[build]] left the binary.
exec ./target/release/herdr-resmon "$@"
