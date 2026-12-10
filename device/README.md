# Analog level sensor — device app

The device app, in Rust on
**[doover-rs](https://github.com/getdoover/doover-rs)** (the Rust equivalent of
`pydoover`). It replaced the Python app that shared `../src/common` with the
processor, keeping its config, UI and notification schemas, its tags, and its
behaviour:

- mA → level / filled percentage / volume, with the volume curve, Radar
  inversion, fluid density scaling of a submersible's column, and a negative
  zero (minimum level below the tank datum);
- `level_reading` stays in metres; `level_reading_display` carries the
  configured Depth Units for this app's own gauge;
- sub-4 mA handling: anything within 3/16 of the input span below the minimum
  (1–4 mA on 4–20 mA) reads as the minimum; only a dead loop (< 1 mA) raises
  `sensor_fault` after 3 samples, clears the derived tags, shows the warning,
  and takes 3 good samples to clear ("Sensor input back in range");
- Signal Filtering (`src/filter.rs`, not in the Python app): None / Light /
  Medium / Heavy, a Kalman filter on the input in mA with a settled time
  constant of 10 s / 60 s / 300 s at any Polling Frequency. It runs after the
  fault check and before the conversion, so level, percentage, volume and the
  alarm are filtered and `raw_level_reading` is not. Nothing is kept across a
  restart: the first sample seeds it and it averages until it settles. A
  sensor fault or a change of profile restarts it. For the first 10 s after
  each start (`WARM_UP`) the level, percentage and volume tags are left as
  they were and the alarm is not checked, so the first value published is an
  average rather than one sample;
- the alarm (`ALARM_SYSTEM.md`): Greater Than / Less Than / Allowed Range on
  the Reading Type (or the deprecated Alarm Source for a legacy null), grace
  period, re-notify interval, per-depth-unit slider keys, sent as the declared
  `level_alarm` notification;
- Operator Sensor Calibration: zero / span / fluid density set from the UI or
  the HMI over `ui_cmds` RPCs (`INVALID` / `UNAVAILABLE` errors as in Python),
  stored in `ui_cmds`, readback tags, reset to configured values, and the
  offline-boot restore from the readback tags.

The processor variant (`../src/analog_level_sensor_processor`, a cloud lambda)
is still Python.

## Layout

| The Python app it replaced                   | Rust                 |
|----------------------------------------------|----------------------|
| `common/common_config.py`, `app_config.py`   | `src/config.rs`      |
| `common/common_tags.py`, `app_tags.py`       | `src/tags.rs`        |
| `common/common_ui.py`, `app_ui.py`           | `src/ui.rs`          |
| `common/common_app.py`                       | `src/conversion.rs`  |
| `alarm.py`                                   | `src/alarm.rs`       |
| `application.py` (alarm wiring)              | `src/device.rs`      |
| `calibration.py`                             | `src/calibration.rs` |
| `app_notifications.py`, `application.py`     | `src/main.rs`        |

The Python app's tests are ported alongside each module (`cargo test`).

## Schemas

`cargo run -- export doover_config.json --app-name analog_level_sensor`
writes the config, UI and notification schemas; CI checks them on every build.

## Env

- `DDA_URI` (default `localhost:50051`), `PLT_URI` (default `127.0.0.1:50053`),
  `APP_KEY` — as for any Doover app.
- `RUST_LOG` — log filter (default `info`). The per-sample reading is logged at
  `debug` (Python logs it at INFO, which at 40 Hz costs a lot of CPU).

## Build

doover-rs is a pinned git dependency (a release tag in `Cargo.toml`). To work
against a local checkout without editing it:

```sh
cargo build --config 'patch."https://github.com/getdoover/doover-rs".doover.path="../../doover-rs/doover"'
```

The image (a static musl binary on `scratch`) builds from this directory:

```sh
docker build -t analog-level-sensor:dev .
```
