#!/bin/sh
# The whole process group of the nest, and nothing else.
N=$(dirname "$(readlink -f "$0")")
kill -- -"$(cat "$N/nest.pid")"
