#!/bin/sh
set -eu
printf '%s\n' 'Use sudo make run or sudo make run-fast for privileged dependency setup.' >&2
exit 1
