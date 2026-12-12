//! An iOS app's Photos access from its TCC rows (#3639, part of #2470).
//!
//! `kTCCServicePhotos` (full access) and `kTCCServicePhotosAdd` (add-only) are separate rows, and
//! reading each alone misreports a device: on iOS 27 a full grant also gives the app add-only
//! access while a stale `kTCCServicePhotosAdd` row can still say 0 (`auth_value` 0). A stored full
//! grant is not proof of what PhotoKit would answer, so it is reported as unverified.
//!
//! Ported from AutoMobile's `IosSimulatorPermissions.ts` (`classifyIosSimulatorPermission`, at
//! `70ee1eb20e`) and checked against its captures, which pair each `sqlite3 -json` row set with
//! PhotoKit's own answer (`testdata/tcc_photos/README.md`).

use serde::Serialize;

/// The first iOS major version where a full Photos grant implies add-only access. Only 27.0 is
/// captured showing it; 26.5 does not imply it.
pub const IMPLIED_ADD_ONLY_MIN_IOS_MAJOR: u32 = 27;

/// One `access` row's grant columns: `auth_value` (0 denied, 2 allowed, 3 limited) on current
/// schemas, `allowed` (0 or 1) on legacy ones.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TccRow {
    pub auth_value: Option<i64>,
    pub allowed: Option<i64>,
}

/// What a Photos service is known to allow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhotosState {
    Granted,
    Denied,
    Limited,
    /// No row, or a value this classifier doesn't know, or a grant it can't verify.
    Unknown,
}

/// Where a state came from, when it isn't the service's own row read as is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PhotosEvidence {
    /// The full grant's row says granted; PhotoKit's answer can't be read from the host.
    StoredTccGrant,
    /// A full grant on iOS 27 or later, with the add-only row missing, stale or not granted.
    ImpliedByFullPhotosGrant,
}

/// One service's state, with how far to trust it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PhotosService {
    pub state: PhotosState,
    /// `false` when the state rests on a stored grant or an inference, not a native answer.
    pub verified: bool,
    pub evidence: Option<PhotosEvidence>,
    pub reason: Option<&'static str>,
}

impl PhotosService {
    const fn plain(state: PhotosState) -> PhotosService {
        PhotosService { state, verified: true, evidence: None, reason: None }
    }
}

/// Both Photos services for one app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PhotosAccess {
    /// `kTCCServicePhotos`: full read and write.
    pub photos: PhotosService,
    /// `kTCCServicePhotosAdd`: add-only.
    pub add_only: PhotosService,
}

/// A runtime's major version from `27.0`, `26` or `27.1.2`; `None` for anything else (`beta`).
pub fn ios_major(version: &str) -> Option<u32> {
    let head = version.trim().split('.').next()?;
    if head.is_empty() || !head.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    head.parse().ok()
}

fn row_state(row: Option<TccRow>) -> PhotosState {
    let Some(row) = row else {
        return PhotosState::Unknown;
    };
    match (row.auth_value, row.allowed) {
        (Some(2), _) => PhotosState::Granted,
        (Some(0), _) => PhotosState::Denied,
        (Some(3), _) => PhotosState::Limited,
        (Some(_), _) => PhotosState::Unknown,
        (None, Some(1)) => PhotosState::Granted,
        (None, Some(0)) => PhotosState::Denied,
        _ => PhotosState::Unknown,
    }
}

/// Classifies the app's Photos access from its two rows (`None` when the table has no row) and
/// the runtime's major version (`None` when unknown, which implies nothing).
pub fn classify(photos: Option<TccRow>, add_only: Option<TccRow>, ios_major: Option<u32>) -> PhotosAccess {
    let photos_state = row_state(photos);
    let photos_service = if photos_state == PhotosState::Granted {
        PhotosService {
            state: PhotosState::Unknown,
            verified: false,
            evidence: Some(PhotosEvidence::StoredTccGrant),
            reason: Some(
                "stored TCC grant for Photos does not establish effective full read/write \
                 authorization; PhotoKit's status is not observable from the host without app \
                 instrumentation",
            ),
        }
    } else {
        PhotosService::plain(photos_state)
    };

    let add_state = row_state(add_only);
    let implied = add_state != PhotosState::Granted
        && photos.and_then(|r| r.auth_value) == Some(2)
        && ios_major.is_some_and(|m| m >= IMPLIED_ADD_ONLY_MIN_IOS_MAJOR);
    let add_service = if implied {
        PhotosService {
            state: PhotosState::Granted,
            verified: false,
            evidence: Some(PhotosEvidence::ImpliedByFullPhotosGrant),
            reason: Some(
                "add-only access is implied by the full kTCCServicePhotos grant; the stored \
                 kTCCServicePhotosAdd row, if present, is stale and not authoritative",
            ),
        }
    } else {
        PhotosService::plain(add_state)
    };
    PhotosAccess { photos: photos_service, add_only: add_service }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    // AutoMobile's captured cases, `test/fixtures/ios-tcc-photos/` at `70ee1eb20e` (iOS 27.0 batch
    // 20261015a, iOS 26.5 batch 20261015b): (name, `sqlite3 -json` rows, PhotoKit probe).
    const CASES: &[(&str, &str, &str)] = &[
        ("ios27.0 none", include_str!("../testdata/tcc_photos/none-tcc.json"), include_str!("../testdata/tcc_photos/none-probe.json")),
        (
            "ios27.0 addonly",
            include_str!("../testdata/tcc_photos/addonly-tcc.json"),
            include_str!("../testdata/tcc_photos/addonly-probe.json"),
        ),
        ("ios27.0 full", include_str!("../testdata/tcc_photos/full-tcc.json"), include_str!("../testdata/tcc_photos/full-probe.json")),
        (
            "ios27.0 revoked",
            include_str!("../testdata/tcc_photos/revoked-tcc.json"),
            include_str!("../testdata/tcc_photos/revoked-probe.json"),
        ),
        ("ios27.0 full2", include_str!("../testdata/tcc_photos/full2-tcc.json"), include_str!("../testdata/tcc_photos/full2-probe.json")),
        (
            "ios26.5 none",
            include_str!("../testdata/tcc_photos/ios26.5/none-tcc.json"),
            include_str!("../testdata/tcc_photos/ios26.5/none-probe.json"),
        ),
        (
            "ios26.5 addonly",
            include_str!("../testdata/tcc_photos/ios26.5/addonly-tcc.json"),
            include_str!("../testdata/tcc_photos/ios26.5/addonly-probe.json"),
        ),
        (
            "ios26.5 full",
            include_str!("../testdata/tcc_photos/ios26.5/full-tcc.json"),
            include_str!("../testdata/tcc_photos/ios26.5/full-probe.json"),
        ),
        (
            "ios26.5 fullclean",
            include_str!("../testdata/tcc_photos/ios26.5/fullclean-tcc.json"),
            include_str!("../testdata/tcc_photos/ios26.5/fullclean-probe.json"),
        ),
        (
            "ios26.5 fulladd",
            include_str!("../testdata/tcc_photos/ios26.5/fulladd-tcc.json"),
            include_str!("../testdata/tcc_photos/ios26.5/fulladd-probe.json"),
        ),
        (
            "ios26.5 revoked",
            include_str!("../testdata/tcc_photos/ios26.5/revoked-tcc.json"),
            include_str!("../testdata/tcc_photos/ios26.5/revoked-probe.json"),
        ),
    ];

    fn rows(text: &str) -> (Option<TccRow>, Option<TccRow>) {
        let text = text.trim();
        let values: Vec<serde_json::Value> = if text.is_empty() { Vec::new() } else { serde_json::from_str(text).unwrap() };
        let find = |service: &str| {
            values
                .iter()
                .find(|v| v["service"] == service)
                .map(|v| TccRow { auth_value: v["auth_value"].as_i64(), allowed: v["allowed"].as_i64() })
        };
        (find("kTCCServicePhotos"), find("kTCCServicePhotosAdd"))
    }

    fn probe_state(probe: &str, level: &str) -> PhotosState {
        let v: serde_json::Value = serde_json::from_str(probe).unwrap();
        match v[level]["name"].as_str().unwrap() {
            "authorized" => PhotosState::Granted,
            "denied" => PhotosState::Denied,
            "notDetermined" => PhotosState::Unknown,
            other => panic!("unmapped PhotoKit status {other}"),
        }
    }

    #[test]
    fn add_only_state_equals_photokit_for_every_capture() {
        for (name, tcc, probe) in CASES {
            let major = if name.starts_with("ios27.0") { 27 } else { 26 };
            let (photos, add) = rows(tcc);
            let got = classify(photos, add, Some(major));
            assert_eq!(got.add_only.state, probe_state(probe, "addOnly"), "{name}");
        }
    }

    #[test]
    fn captured_full_grants_are_implied_only_on_27() {
        for (name, tcc, _) in CASES {
            let (photos, add) = rows(tcc);
            let full = photos.and_then(|r| r.auth_value) == Some(2);
            let on27 = classify(photos, add, Some(27)).add_only;
            let on26 = classify(photos, add, Some(26)).add_only;
            assert_eq!(on26.evidence, None, "{name}");
            assert!(on26.verified, "{name}");
            let add_granted = add.and_then(|r| r.auth_value) == Some(2);
            if full && !add_granted {
                assert_eq!(on27.evidence, Some(PhotosEvidence::ImpliedByFullPhotosGrant), "{name}");
                assert!(!on27.verified, "{name}");
            } else {
                assert_eq!(on27.evidence, None, "{name}");
            }
        }
    }

    #[test]
    fn a_stale_add_row_is_overridden_by_a_full_grant_on_27() {
        let (_, tcc, _) = CASES.iter().find(|c| c.0 == "ios27.0 full2").unwrap();
        let (photos, add) = rows(tcc);
        assert_eq!(add.unwrap().auth_value, Some(0));
        let got = classify(photos, add, Some(27));
        assert_eq!(got.add_only.state, PhotosState::Granted);
        assert!(got.add_only.reason.unwrap().contains("stale"));
        // The stored row alone would have said denied.
        assert_eq!(classify(None, add, Some(27)).add_only.state, PhotosState::Denied);
    }

    #[test]
    fn a_stored_full_grant_is_unverified_not_granted() {
        for (name, tcc, _) in CASES {
            let (photos, add) = rows(tcc);
            let got = classify(photos, add, Some(27)).photos;
            if photos.and_then(|r| r.auth_value) == Some(2) {
                assert_eq!(got.state, PhotosState::Unknown, "{name}");
                assert!(!got.verified, "{name}");
                assert_eq!(got.evidence, Some(PhotosEvidence::StoredTccGrant), "{name}");
                assert!(got.reason.is_some(), "{name}");
            } else {
                assert_eq!(got.evidence, None, "{name}");
            }
        }
        let revoked = CASES.iter().find(|c| c.0 == "ios27.0 revoked").unwrap();
        let (photos, add) = rows(revoked.1);
        assert_eq!(classify(photos, add, Some(27)).photos.state, PhotosState::Denied);
    }

    #[test]
    fn the_version_table_gates_the_inference() {
        let full = Some(TccRow { auth_value: Some(2), allowed: None });
        let stale = Some(TccRow { auth_value: Some(0), allowed: None });
        for (version, inferred) in
            [("27.0", true), ("27.1", true), ("28.0", true), ("26.99", false), ("26", false), ("", false), ("beta", false)]
        {
            let got = classify(full, stale, ios_major(version)).add_only;
            if inferred {
                assert_eq!(got.state, PhotosState::Granted, "{version}");
                assert_eq!(got.evidence, Some(PhotosEvidence::ImpliedByFullPhotosGrant));
            } else {
                assert_eq!(got, PhotosService::plain(PhotosState::Denied), "{version}");
            }
        }
        assert_eq!(classify(full, stale, None).add_only.state, PhotosState::Denied);
    }

    #[test]
    fn only_a_full_grant_implies_add_only() {
        for value in [Some(0), Some(1), Some(3), None] {
            let photos = Some(TccRow { auth_value: value, allowed: None });
            assert_eq!(classify(photos, None, Some(27)).add_only.state, PhotosState::Unknown);
        }
        assert_eq!(classify(None, None, Some(27)).add_only.state, PhotosState::Unknown);
    }

    #[test]
    fn a_granted_add_row_is_read_as_is() {
        let add = Some(TccRow { auth_value: Some(2), allowed: None });
        let photos = Some(TccRow { auth_value: Some(2), allowed: None });
        assert_eq!(classify(photos, add, Some(27)).add_only, PhotosService::plain(PhotosState::Granted));
    }

    #[test]
    fn limited_and_legacy_rows() {
        let limited = Some(TccRow { auth_value: Some(3), allowed: None });
        assert_eq!(classify(limited, None, Some(27)).photos.state, PhotosState::Limited);
        let allowed = |v| Some(TccRow { auth_value: None, allowed: Some(v) });
        assert_eq!(classify(None, allowed(1), None).add_only.state, PhotosState::Granted);
        assert_eq!(classify(None, allowed(0), None).add_only.state, PhotosState::Denied);
        assert_eq!(classify(None, allowed(7), None).add_only.state, PhotosState::Unknown);
        // auth_value wins over allowed when both are present.
        let both = Some(TccRow { auth_value: Some(0), allowed: Some(1) });
        assert_eq!(classify(None, both, None).add_only.state, PhotosState::Denied);
    }

    #[test]
    fn ios_major_reads_the_leading_number() {
        assert_eq!(ios_major("27.0"), Some(27));
        assert_eq!(ios_major(" 26 "), Some(26));
        assert_eq!(ios_major("27.1.2"), Some(27));
        assert_eq!(ios_major("beta"), None);
        assert_eq!(ios_major("-1"), None);
        assert_eq!(ios_major(""), None);
    }
}
