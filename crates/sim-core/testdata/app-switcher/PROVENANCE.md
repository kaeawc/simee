# app-switcher captures

Real `XCUIApplication.debugDescription` dumps of SpringBoard, copied unchanged from AutoMobile at
commit `70ee1eb20e` (`ios/control-proxy/Tests/CtrlProxyTests/Fixtures/recent-apps/`), with
AutoMobile's Apache-2.0 `LICENSE`. AutoMobile's other two recent-apps captures,
`test/fixtures/ios-app-switcher/ios27_2-ipad-stage-manager-strip-no-switcher.txt` and
`…-switcher-open.txt`, are byte-identical to the files of the same name here, so these 11 files are
all 13 captures. `foreground::tests::app_switcher_captures` checks each against the answer of
AutoMobile's TypeScript classifier (`src/features/observe/ios/AppSwitcherSnapshotClassifier.ts`).

iPhone (`isPad: false` in AutoMobile's tests):

- `ios26_5-safari-foreground-no-switcher.txt`, `ios27_0-safari-foreground-no-switcher.txt`: Safari
  in front; SpringBoard keeps a full-size card behind it. Not the switcher.
- `ios26_5-safari-switcher-open.txt`, `ios27_0-safari-switcher-open.txt`: the App Switcher, scaled
  cards. The switcher.
- `ios27_0-home-screen-no-switcher.txt`: the home screen. Not the switcher.

iPad, iOS 27.2:

- `ios27_2-ipad-stage-manager-files-focused.txt`, `…-reminders-focused.txt`,
  `…-strip-no-switcher.txt`: Stage Manager with an app on stage and small strip cards (under 0.15
  of the content view's width) at its left. Not the switcher.
- `ios27_2-ipad-stage-manager-switcher-open.txt`: the switcher opened in Stage Manager; the strip
  cards move partly off screen. The switcher.
- `ios27_2-ipad-windowed-files-floating-focused.txt`: a floating Files window in front. Not the
  switcher, but its scaled card has no value and AutoMobile's TypeScript classifier, which
  `app_switcher` follows, reads it as the switcher; only its Swift twin's iPad-only rule (a card with
  no value is a live window) tells them apart (#3747).
- `ios27_2-ipad-windowed-files-parked-after-home.txt`: Home parked the Files window, whose scaled
  card reports `value: Stashed`. Not the switcher.
