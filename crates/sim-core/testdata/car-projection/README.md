# Android Auto projection captures

`dumpsys activity services` from an API 36 emulator, copied verbatim from AutoMobile's
`test/fixtures/android-auto-projection/` at `9064fa8e98` (Apache-2.0). Do not trim them: the
parser's block boundaries depend on the whole dump.

- `services-one-bound.txt`: Android Auto projecting, with the automotive fixture app
  (`dev.jasonpearson.automobile.automotivefixture`, user 0) bound by `gearhead:projection`.
- `services-none-bound.txt`: the same phone after projection ended; no app bound.

Used by `car_projection`'s tests (#3579).
