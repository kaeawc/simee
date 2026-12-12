# car-templates fixtures

`fixture-list-bundle.txt` is the output of `adb shell content call --user 0 --uri
content://<fixture>.automobile.carapptemplates --method snapshot`, captured verbatim on
2026-11-10 from a `google_apis_playstore` API 36 arm64 emulator with no Google account, Android
Auto 18.1.664404 projecting to a headless DHU 2.1, with AutoMobile's automotive fixture app open
and its List template shown on the head unit. No host path appears in it.

Copied from AutoMobile's `test/fixtures/android-auto-projection/fixture-list-bundle.txt` at
`9064fa8e98`; the provenance is the comment in its `test/helpers/androidAutoProjectionFixtures.ts`.
