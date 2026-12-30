#!/bin/sh
# Cargo invokes the wrapper only for workspace members, not registry dependencies.
case "$0" in
    */coverage-unit.sh)
        for arg in "$@"; do
            if test "$arg" = --test; then
                exec "$@" -C instrument-coverage -Zcoverage-options=branch
            fi
        done
        exec "$@"
        ;;
    */coverage-process.sh)
        for arg in "$@"; do
            case "$arg" in
                *apps/i/src/main.rs|*tests/agent.rs) exec "$@" -C instrument-coverage -Zcoverage-options=branch ;;
            esac
        done
        exec "$@"
        ;;
esac
exec "$@" -C instrument-coverage -Zcoverage-options=branch
