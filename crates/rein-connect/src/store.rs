//! Postgres persistence (ADR-012).
//!
//! All queries are runtime-checked (`sqlx::query_as` with `FromRow`) rather
//! than compile-time-checked macros. `sqlx-cli` is not installed in this
//! environment, so there is no offline metadata to check in; the schema is
//! applied from `migrations/` at boot and every query is exercised by the
//! Docker-backed integration tests.

use chrono::{DateTime, Duration, Utc};
use rein_protocol::{
    ConnectDevice, ConnectDeviceKind, ConnectSessionTokens, ConnectUser, CostSource, MachineHost,
    MachineHostKind, MachineSummary, PairScope, PairingState, PresenceUpdate, UsageBucket,
    UsageBucketPoint, UsageEvent, UsageGroup, UsageGroupBy, UsageProvenance, UsageReport,
    UsageScope, UsageSyncResponse, UsageSyncRow, UsageTotals, skills::SkillEnablement,
};
use sqlx::Row as _;
use sqlx::postgres::PgPoolOptions;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::config::Config;
use crate::crypto::{
    Envelope, Keystore, SealedSecret, b64, generate_short_code, hash_pairing_code,
    hash_refresh_token, random_b64, verify_pairing_secret,
};
use crate::error::{AppError, Result};
use crate::jwt::{AccessClaims, issue_access_token};

/// Columns returned when reading an envelope-encrypted secret.
type SecretColumns = (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>);

/// A user row.
#[derive(Clone, Debug, FromRow)]
pub struct UserRow {
    /// User id.
    pub id: Uuid,
    /// Primary email.
    pub email: Option<String>,
    /// Display name.
    pub display_name: Option<String>,
    /// Avatar URL.
    pub avatar_url: Option<String>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Whether new sign-ins require approval from an existing device (ADR-121).
    /// Populated by `authenticate` and `user`; queries that omit it get `false`.
    #[sqlx(default)]
    pub require_device_approval: bool,
    /// The account's "Sync skills and MCP servers" switch (ADR-135).
    /// Populated by `authenticate` and `user`; only those rows are read for
    /// it, so the `false` a query that omits it gets is never acted on.
    #[sqlx(default)]
    pub library_sync: bool,
    /// Grows with every write of that switch (ADR-135). Populated like
    /// `library_sync`.
    #[sqlx(default)]
    pub library_sync_revision: i64,
}

/// An identity row.
#[derive(Clone, Debug, FromRow)]
pub struct IdentityRow {
    /// Identity id.
    pub id: Uuid,
    /// Owner.
    pub user_id: Uuid,
    /// Configured provider id.
    pub provider_id: String,
    /// Issuer.
    pub issuer: String,
    /// Subject.
    pub subject: String,
    /// Email at last login.
    pub email: Option<String>,
    /// Verified flag.
    pub email_verified: bool,
}

/// Who asks to rename a computer (ADR-141): the signed-in device. The
/// store reads its kind and machine itself, inside the rename.
#[derive(Clone, Copy, Debug)]
pub struct RenameBy {
    /// The caller's account.
    pub user_id: Uuid,
    /// The caller's device.
    pub device_id: Uuid,
}

/// Which computer a rename names.
#[derive(Clone, Copy, Debug)]
pub enum RenameTarget {
    /// The machine itself.
    Machine(Uuid),
    /// The device row of the machine's daemon, as Settings → Devices lists it.
    Device(Uuid),
}

/// A removal from the device list or the host map.
#[derive(Clone, Copy, Debug)]
pub enum RemovalTarget {
    /// A device, including its computer if it is the current daemon.
    Device(Uuid),
    /// Only this installation. Refuse if it now owns a computer.
    PreviousInstallation(Uuid),
    /// The machine and the daemon the person saw when confirming removal.
    Machine(Uuid, Option<Uuid>),
}

/// The removal committed under the account lock. An old daemon can be
/// revoked without removing the machine that now runs its replacement.
pub struct AccountRemoval {
    /// Machine deleted, if any.
    pub machine_id: Option<Uuid>,
    /// Devices revoked and the machines to tell about each one.
    pub revoked: Vec<(Uuid, Vec<Uuid>)>,
}

/// A computer renamed by [`Store::rename_computer`].
#[derive(Clone, Debug)]
pub struct ComputerRenamed {
    /// The machine.
    pub machine_id: Uuid,
    /// Its name now.
    pub name: String,
    /// Its daemon's device row, renamed with it, when it has a live one.
    pub device: Option<DeviceRow>,
}

/// A device row.
#[derive(Clone, Debug, FromRow)]
pub struct DeviceRow {
    /// Device id.
    pub id: Uuid,
    /// Owner.
    pub user_id: Uuid,
    /// Machine for a daemon device.
    pub machine_id: Option<Uuid>,
    /// `daemon|desktop|mobile|web`.
    pub kind: String,
    /// Display name.
    pub name: String,
    /// Ed25519 proof key.
    pub proof_public_key: Vec<u8>,
    /// X25519 Noise static key.
    pub noise_static_public_key: Option<Vec<u8>>,
    /// Platform.
    pub platform: Option<String>,
    /// Last seen.
    pub last_seen: Option<DateTime<Utc>>,
    /// Revocation time.
    pub revoked_at: Option<DateTime<Utc>>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// The computer a client app runs on (ADR-100). Read only by the queries
    /// that list devices for people; the rest leave it out and get `None`.
    #[sqlx(default)]
    pub host_machine_id: Option<Uuid>,
}

impl DeviceRow {
    /// The wire representation.
    pub fn to_wire(&self) -> ConnectDevice {
        ConnectDevice {
            id: self.id.to_string(),
            kind: ConnectDeviceKind::parse(&self.kind).unwrap_or(ConnectDeviceKind::Web),
            name: self.name.clone(),
            machine_id: self.machine_id.map(|id| id.to_string()),
            proof_public_key: b64(&self.proof_public_key),
            noise_static_public_key: self.noise_static_public_key.as_deref().map(b64),
            platform: self.platform.clone(),
            created_at: self.created_at,
            last_seen: self.last_seen,
            revoked_at: self.revoked_at,
            scopes: Vec::new(),
            account_trusted: false,
            link_expires_at: None,
            host_machine_id: self.host_machine_id.map(|id| id.to_string()),
        }
    }
}

/// A device linked to a machine, with its link, as one consistent read.
#[derive(Clone, Debug, FromRow)]
struct LinkedDeviceRow {
    #[sqlx(flatten)]
    device: DeviceRow,
    scopes: Vec<String>,
    origin: String,
    account_links: bool,
    /// The latest expiry among the device's live sessions.
    session_expires_at: Option<DateTime<Utc>>,
}

impl LinkedDeviceRow {
    /// Only an account link is vouched for, and only once the daemon said it
    /// admits such devices (ADR-097). A pairing claimed with a code or QR is
    /// confirmed on the host by comparing that code, exactly as before
    /// account links, so both screens show it.
    fn into_wire(self) -> ConnectDevice {
        let mut wire = self.device.to_wire();
        wire.scopes = parse_scopes(&self.scopes);
        wire.account_trusted = self.account_links && self.origin == "account";
        // An account link holds only while a session does: the daemon voids
        // it after this on its own clock, sweep or not.
        if wire.account_trusted {
            wire.link_expires_at = self.session_expires_at;
        }
        wire
    }
}

/// One phone registered for push alerts (ADR-051, ADR-052).
#[derive(Clone, Debug, FromRow)]
pub struct PushDeviceRow {
    /// Row id.
    pub id: Uuid,
    /// Owner.
    pub user_id: Uuid,
    /// rein-connect device id this install signed in as.
    pub device_id: String,
    /// Push token: an FCM registration token on Android, an APNs device token
    /// on iOS.
    pub token: String,
    /// `android` or `ios`.
    pub platform: String,
    /// Android package name, so FCM can restrict the message to it.
    pub package_name: Option<String>,
    /// App version, for diagnostics.
    pub app_version: Option<String>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Last registration or rotation.
    pub updated_at: DateTime<Utc>,
    /// Times the provider refused this token for the app since it last took
    /// an alert (ADR-219).
    pub token_strikes: i32,
    /// Whether it is alerted when a turn completes (ADR-269).
    pub finished: bool,
    /// Whether its build handles the quiet frame that removes one thread's
    /// notification (ADR-269).
    pub clears: bool,
}

/// One alert claimed from the push outbox (ADR-219), with the registration it
/// is for as it stands now.
#[derive(Clone, Debug)]
pub struct PushRetryRow {
    /// Row id; also the alert's `apns-id`.
    pub id: Uuid,
    /// Owner.
    pub user_id: Uuid,
    /// The registration it goes to.
    pub device: PushDeviceRow,
    /// The alert's APNs collapse id, or empty.
    pub thread_key: String,
    /// `attention`, `finished`, `working` or `device`.
    pub kind: String,
    /// The sealed alert fields.
    pub sealed: SealedSecret,
    /// Attempts made so far, this one included.
    pub attempts: i32,
    /// When the relay stops trying.
    pub expires_at: DateTime<Utc>,
}

/// One transition an outbox alert announces (ADR-219).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushAlertMember {
    /// The thread, as the baseline (`push_thread_states`) keys it.
    pub thread_id: String,
    /// The transition id.
    pub transition: String,
    /// The computer it came from, when its daemon has one.
    pub machine_id: Option<Uuid>,
}

/// One sealed copy of an alert for one registration.
#[derive(Clone, Debug)]
pub struct NewPushRow {
    /// The row's id, the same on every attempt; also the APNs id.
    pub id: Uuid,
    /// The registration it goes to.
    pub push_device_id: Uuid,
    /// This copy's APNs collapse id, or empty.
    pub thread_key: String,
    /// The transitions this copy is for: the alert's own or, for a phone that
    /// muted finished turns, its failures or the one finish it clears the
    /// thread's notification for (ADR-269).
    pub members: Vec<PushAlertMember>,
    /// The alert's fields, sealed for this row.
    pub sealed: SealedSecret,
}

/// An alert to write to the outbox before it is sent (ADR-219).
#[derive(Clone, Debug)]
pub struct NewPushAlert<'a> {
    /// Owner.
    pub user_id: Uuid,
    /// `attention`, `finished`, `working` or `device`.
    pub kind: &'a str,
    /// The transitions it announces; empty for a sign-in.
    pub members: &'a [PushAlertMember],
    /// When the relay stops trying.
    pub expires_at: DateTime<Utc>,
    /// One row per registration it goes to; one that muted finished turns can
    /// have several (ADR-269).
    pub rows: Vec<NewPushRow>,
    /// The relay process writing it, which clears the finish it marked
    /// pending for these threads (see [`Store::claim_push_transition`]).
    pub relay: Option<Uuid>,
}

/// Transitions as the outbox's three array columns: thread ids, transition ids
/// and computers.
fn member_columns(members: &[PushAlertMember]) -> (Vec<&str>, Vec<&str>, Vec<Option<Uuid>>) {
    (
        members
            .iter()
            .map(|member| member.thread_id.as_str())
            .collect(),
        members
            .iter()
            .map(|member| member.transition.as_str())
            .collect(),
        members.iter().map(|member| member.machine_id).collect(),
    )
}

/// Whether outbox row `o` still announces something (ADR-219): it names no
/// thread (a sign-in), or one of its transitions is still its thread's latest
/// for its kind and that thread's computer is switched on.
///
/// A request for the person (`attention`) and a Live Update (`working`) are
/// replaced by any later state of their thread; a finish only by a later
/// finish, so an iPhone's waiting finish survives the next turn's start (the
/// same rules as the in-memory `superseded_by`). A grouped alert stays while
/// any of its threads still stands. A thread with no baseline row (swept long
/// after) counts as standing. The computer check is `Store::machine_enabled`.
const PUSH_OUTBOX_LIVE: &str = "(cardinality(o.thread_ids) = 0 OR EXISTS (
    SELECT 1
    FROM unnest(o.thread_ids, o.transitions, o.machine_ids)
         AS m(thread_id, transition, machine_id)
    LEFT JOIN push_thread_states s ON s.user_id = o.user_id AND s.thread_id = m.thread_id
    WHERE (s.user_id IS NULL
           OR (o.kind = 'finished'
               AND (s.finished_transition IS NULL OR s.finished_transition = m.transition))
           OR (o.kind <> 'finished' AND s.transition = m.transition))
      AND (m.machine_id IS NULL OR COALESCE((
           SELECT COALESCE(hs.enabled, TRUE)
           FROM machine_hosts h
           LEFT JOIN machine_host_settings hs ON hs.machine_id = h.machine_id AND hs.name = h.name
           WHERE h.machine_id = m.machine_id
           ORDER BY (h.kind = 'host') DESC, h.ordinal ASC, h.created_at ASC, h.id ASC
           LIMIT 1), TRUE))))";

/// How long a thread's later alerts wait behind a finish another relay holds
/// and has not written yet (ADR-219, amended 2026-12-21). A relay writes its
/// finish within the group window (a second by default) plus its account
/// queue; past this the holder is taken to have stopped and the wait ends.
/// The SQL below spells the same span.
pub const PUSH_FINISH_HOLD: std::time::Duration = std::time::Duration::from_secs(60);

/// Whether outbox row `o` must wait (ADR-219, amended 2026-12-21): one of its
/// threads has a finish a relay marked pending at ingestion and has not
/// written yet, and the row is not that finish. A finish's later alerts never
/// overtake it, even when the next turn reached another relay first.
const PUSH_OUTBOX_HELD: &str = "EXISTS (
    SELECT 1
    FROM unnest(o.thread_ids, o.transitions) AS fm(thread_id, transition)
    JOIN push_thread_states fs ON fs.user_id = o.user_id AND fs.thread_id = fm.thread_id
    WHERE fs.finish_pending_at > now() - interval '60 seconds'
      AND fs.finished_transition IS DISTINCT FROM fm.transition)";

/// When a held row (see [`PUSH_OUTBOX_HELD`]) may go at the latest, or NULL
/// when it is not held.
const PUSH_OUTBOX_HELD_UNTIL: &str = "(
    SELECT max(fs.finish_pending_at) + interval '60 seconds'
    FROM unnest(o.thread_ids, o.transitions) AS fm(thread_id, transition)
    JOIN push_thread_states fs ON fs.user_id = o.user_id AND fs.thread_id = fm.thread_id
    WHERE fs.finish_pending_at > now() - interval '60 seconds'
      AND fs.finished_transition IS DISTINCT FROM fm.transition)";

/// Whether outbox row `o`'s registration may still be sent to: it belongs to
/// the row's account, is not dead, and its device is the account's and not
/// removed.
const PUSH_OUTBOX_ELIGIBLE: &str = "EXISTS (
    SELECT 1 FROM push_devices rp
    JOIN devices rd ON rd.id::text = rp.device_id
    WHERE rp.id = o.push_device_id AND rp.user_id = o.user_id AND rp.dead_at IS NULL
      AND rd.user_id = o.user_id AND rd.revoked_at IS NULL)";

/// A machine row.
#[derive(Clone, Debug, FromRow)]
pub struct MachineRow {
    /// Machine id.
    pub id: Uuid,
    /// Owner.
    pub user_id: Uuid,
    /// Display name.
    pub name: String,
    /// Owning daemon device.
    pub daemon_device_id: Option<Uuid>,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Update time.
    pub updated_at: DateTime<Utc>,
}

/// Combined authorisation result for a relay `Open` frame (ADR-178).
#[derive(Debug, Clone, FromRow)]
pub struct RelayOpenAuth {
    /// Owning user id of the target machine.
    pub user_id: Uuid,
    /// Owning daemon device id of the target machine, if registered.
    pub daemon_device_id: Option<Uuid>,
    /// Whether the requesting client device may reach the target machine.
    pub device_allowed: bool,
    /// Whether the target machine's primary host is enabled.
    pub target_enabled: bool,
    /// Whether the calling daemon's own machine host is enabled (true when N/A).
    pub own_enabled: bool,
}

/// A host row.
#[derive(Clone, Debug, FromRow)]
pub struct HostRow {
    /// Host id.
    pub id: Uuid,
    /// Machine.
    pub machine_id: Uuid,
    /// Display name.
    pub name: String,
    /// `host|wsl`.
    pub kind: String,
    /// WSL distro.
    pub distro: Option<String>,
    /// The account-wide switch from `machine_host_settings` (ADR-057).
    pub enabled: bool,
}

/// The columns [`HostRow`] reads, joined with the host's switch. A host with
/// no settings row has never been switched off.
const HOST_COLUMNS: &str = "h.id, h.machine_id, h.name, h.kind, h.distro,
     COALESCE(s.enabled, TRUE) AS enabled
     FROM machine_hosts h
     LEFT JOIN machine_host_settings s ON s.machine_id = h.machine_id AND s.name = h.name";

impl HostRow {
    /// The wire representation.
    pub fn to_wire(&self) -> MachineHost {
        MachineHost {
            id: self.id.to_string(),
            name: self.name.clone(),
            kind: if self.kind == "wsl" {
                MachineHostKind::Wsl
            } else {
                MachineHostKind::Host
            },
            distro: self.distro.clone(),
            enabled: self.enabled,
        }
    }
}

/// The machine's main host: the daemon's own host, which is the first
/// `kind = host` row, or the first row for a daemon that runs inside WSL and
/// so reports itself as a distribution (ADR-057).
pub fn main_host(hosts: &[HostRow]) -> Option<&HostRow> {
    hosts
        .iter()
        .find(|host| host.kind == "host")
        .or_else(|| hosts.first())
}

/// A session row.
#[derive(Clone, Debug, FromRow)]
pub struct SessionRow {
    /// Session id.
    pub id: Uuid,
    /// Refresh family.
    pub family_id: Uuid,
    /// Owner.
    pub user_id: Uuid,
    /// Device.
    pub device_id: Uuid,
    /// Refresh-token hash.
    pub refresh_hash: String,
    /// Access-token id.
    pub access_jti: Uuid,
    /// Issued at.
    pub issued_at: DateTime<Utc>,
    /// Refresh expiry.
    pub expires_at: DateTime<Utc>,
    /// Rotation time.
    pub rotated_at: Option<DateTime<Utc>>,
    /// Successor row.
    pub replaced_by: Option<Uuid>,
    /// Encrypted successor refresh token for the grace window.
    pub successor_secret: Option<Vec<u8>>,
    /// Revocation time.
    pub revoked_at: Option<DateTime<Utc>>,
    /// Reason.
    pub revoke_reason: Option<String>,
}

/// A pairing row.
#[derive(Clone, Debug, FromRow)]
pub struct PairingRow {
    /// Pairing id.
    pub id: Uuid,
    /// Machine.
    pub machine_id: Uuid,
    /// Creating device.
    pub created_by_device_id: Uuid,
    /// Secret hash.
    pub secret_hash: String,
    /// State.
    pub state: String,
    /// Expiry.
    pub expires_at: DateTime<Utc>,
    /// Claiming device.
    pub claimed_by_device_id: Option<Uuid>,
    /// Claim time.
    pub claimed_at: Option<DateTime<Utc>>,
    /// Failed attempts.
    pub attempts: i32,
    /// Creation time.
    pub created_at: DateTime<Utc>,
    /// Scopes the claiming device will hold.
    pub scopes: Vec<String>,
}

impl PairingRow {
    /// The wire representation, computing expiry lazily.
    pub fn to_wire(&self, now: DateTime<Utc>) -> rein_protocol::PairingInfo {
        let state = if self.state == "pending" && self.expires_at <= now {
            PairingState::Expired
        } else {
            match self.state.as_str() {
                "claimed" => PairingState::Claimed,
                "revoked" => PairingState::Revoked,
                "expired" => PairingState::Expired,
                _ => PairingState::Pending,
            }
        };
        rein_protocol::PairingInfo {
            id: self.id.to_string(),
            machine_id: self.machine_id.to_string(),
            state,
            created_at: self.created_at,
            expires_at: self.expires_at,
            claimed_by_device_id: self.claimed_by_device_id.map(|id| id.to_string()),
            scopes: parse_scopes(&self.scopes),
        }
    }
}

/// Parses stored scope spellings, dropping any this build does not know.
pub fn parse_scopes(values: &[String]) -> Vec<PairScope> {
    PairScope::normalize(values.iter().filter_map(|value| PairScope::parse(value)))
}

fn scope_strings(scopes: &[PairScope]) -> Vec<String> {
    scopes
        .iter()
        .map(|scope| scope.as_str().to_owned())
        .collect()
}

/// An OIDC login flow.
#[derive(Clone, Debug, FromRow)]
pub struct AuthFlowRow {
    /// Flow id.
    pub id: Uuid,
    /// Provider.
    pub provider_id: String,
    /// State.
    pub state: String,
    /// Nonce.
    pub nonce: String,
    /// PKCE verifier.
    pub pkce_verifier: String,
    /// Redirect URI.
    pub redirect_uri: String,
    /// Device kind.
    pub device_kind: String,
    /// Device name.
    pub device_name: String,
    /// Proof key.
    pub proof_public_key: Vec<u8>,
    /// Noise key.
    pub noise_static_public_key: Option<Vec<u8>>,
    /// Platform.
    pub platform: Option<String>,
    /// Machine name for daemons.
    pub machine_name: Option<String>,
    /// Expiry.
    pub expires_at: DateTime<Utc>,
}

/// A device authorization grant.
#[derive(Clone, Debug, FromRow)]
pub struct DeviceGrantRow {
    /// Grant id.
    pub id: Uuid,
    /// Provider.
    pub provider_id: String,
    /// Provider device code.
    pub device_code: String,
    /// User code.
    pub user_code: String,
    /// Verification URI.
    pub verification_uri: String,
    /// Verification URI with the code.
    pub verification_uri_complete: Option<String>,
    /// Poll interval.
    pub interval_secs: i32,
    /// Expiry.
    pub expires_at: DateTime<Utc>,
    /// State.
    pub status: String,
    /// Device kind.
    pub device_kind: String,
    /// Device name.
    pub device_name: String,
    /// Proof key.
    pub proof_public_key: Vec<u8>,
    /// Noise key.
    pub noise_static_public_key: Option<Vec<u8>>,
    /// Platform.
    pub platform: Option<String>,
    /// Machine name.
    pub machine_name: Option<String>,
    /// Owner, after approval.
    pub user_id: Option<Uuid>,
    /// Device, after approval.
    pub device_id: Option<Uuid>,
    /// Session issued when the grant was approved.
    pub session_id: Option<Uuid>,
    /// Envelope-encrypted refresh token for idempotent polls.
    pub refresh_ciphertext: Option<Vec<u8>>,
    /// Last poll.
    pub last_polled_at: Option<DateTime<Utc>>,
}

/// An audit row.
#[derive(Clone, Debug, FromRow)]
pub struct AuditRow {
    /// Id/cursor.
    pub id: i64,
    /// Acting device.
    pub actor_device_id: Option<Uuid>,
    /// Action.
    pub action: String,
    /// Target type.
    pub target_type: Option<String>,
    /// Target id.
    pub target_id: Option<String>,
    /// Metadata.
    pub metadata: serde_json::Value,
    /// Time.
    pub at: DateTime<Utc>,
}

/// Device registration input.
#[derive(Clone, Debug)]
pub struct NewDevice {
    /// Kind.
    pub kind: ConnectDeviceKind,
    /// Name.
    pub name: String,
    /// Ed25519 proof key.
    pub proof_public_key: Vec<u8>,
    /// X25519 Noise key.
    pub noise_static_public_key: Option<Vec<u8>>,
    /// Platform.
    pub platform: Option<String>,
    /// Machine name for daemons.
    pub machine_name: Option<String>,
}

/// Inputs for storing a new device authorization grant.
#[derive(Clone, Copy, Debug)]
pub struct NewDeviceGrant<'a> {
    /// Provider id.
    pub provider_id: &'a str,
    /// Provider device code.
    pub device_code: &'a str,
    /// User-facing code.
    pub user_code: &'a str,
    /// Verification URI.
    pub verification_uri: &'a str,
    /// Verification URI including the code.
    pub verification_uri_complete: Option<&'a str>,
    /// Poll interval.
    pub interval_secs: i32,
    /// Lifetime in seconds.
    pub expires_in: i64,
    /// Device registration.
    pub device: &'a NewDevice,
}

/// Result of a login/device-grant approval.
#[derive(Clone, Debug)]
pub struct Authenticated {
    /// User row.
    pub user: UserRow,
    /// Device row.
    pub device: DeviceRow,
    /// Session row.
    pub session: SessionRow,
    /// The device is waiting for another device's approval (ADR-121).
    pub approval: Option<PendingApproval>,
}

/// Who approves a computer's sign-in (ADR-096, ADR-121).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrantApprover {
    /// The approving account.
    pub user_id: Uuid,
    /// The approving app device.
    pub device_id: Uuid,
    /// The desktop app approving the daemon it reaches over loopback, so it
    /// runs on that computer (ADR-100's `host_machine_id`).
    pub on_this_computer: bool,
}

/// A device waiting for approval from an existing device (ADR-121).
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct PendingApproval {
    /// The waiting device.
    pub device_id: Uuid,
    /// The code both screens show, so the person can tell devices apart.
    pub code: String,
    /// When the request lapses and the device is removed.
    pub expires_at: DateTime<Utc>,
}

/// How long a new device may wait for approval (ADR-121).
pub const DEVICE_APPROVAL_TTL_MINUTES: i64 = 10;

/// A device that signed in to an account that already had devices
/// (ADR-121), for the alert the account's other devices get.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSignIn {
    /// The account.
    pub user_id: Uuid,
    /// The new device.
    pub device_id: Uuid,
    /// Its name.
    pub name: String,
    /// `daemon|desktop|mobile|web`.
    pub kind: String,
    /// Its approval code, when the account asks for approval.
    pub approval_code: Option<String>,
}

/// New sign-ins waiting for their alert; one relay task drains them, as
/// [`Relinked`] is drained.
#[derive(Debug, Default)]
pub struct NewSignIns {
    queue: std::sync::Mutex<Vec<NewSignIn>>,
    wake: tokio::sync::Notify,
}

impl NewSignIns {
    fn push(&self, sign_in: NewSignIn) {
        self.queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(sign_in);
        self.wake.notify_one();
    }

    /// The sign-ins since the last call, waiting until there is one.
    pub async fn next(&self) -> Vec<NewSignIn> {
        loop {
            let batch = std::mem::take(
                &mut *self
                    .queue
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            );
            if !batch.is_empty() {
                return batch;
            }
            self.wake.notified().await;
        }
    }
}

/// A six-digit code for a waiting device.
fn approval_code() -> String {
    use rand::Rng as _;
    format!("{:06}", rand::rng().random_range(0..1_000_000u32))
}

/// Issued tokens plus their session row.
#[derive(Clone, Debug)]
pub struct IssuedSession {
    /// Tokens.
    pub tokens: ConnectSessionTokens,
    /// Session row.
    pub session: SessionRow,
}

/// Rotation outcome before touching the database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReuseDecision {
    /// The token is fresh and should rotate.
    Rotate,
    /// The token was rotated inside the grace window; reissue its successor.
    ReplaySuccessor,
    /// The token was reused outside the window; revoke the family.
    RevokeFamily,
}

/// Classifies a refresh-token presentation.
pub fn classify_reuse(
    rotated_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    grace: Duration,
) -> ReuseDecision {
    match rotated_at {
        None => ReuseDecision::Rotate,
        Some(rotated_at) if now - rotated_at <= grace => ReuseDecision::ReplaySuccessor,
        Some(_) => ReuseDecision::RevokeFamily,
    }
}

/// Rows one retention sweep deleted, per table (ADR-070).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SweepCounts {
    pub auth_flows: u64,
    pub device_grants: u64,
    pub pairings: u64,
    pub sessions: u64,
    pub limit_snapshots: u64,
    pub audit: u64,
    pub usage: u64,
    /// Rotated refresh-token rows slimmed to a tombstone after the grace.
    pub tombstoned_sessions: u64,
    /// Push alert de-duplication rows nobody touched for a month.
    pub push_thread_states: u64,
    /// Devices removed longer ago than the revoked-device window.
    pub devices: u64,
    /// Computers none of whose devices is live or recently removed.
    pub machines: u64,
    /// Push registrations no live device owns, or that were not renewed in
    /// the push-device window.
    pub push_devices: u64,
    /// Vault edit decisions older than 30 days (ADR-248).
    pub vault_edits: u64,
}

impl SweepCounts {
    /// Every deleted row.
    pub fn total(&self) -> u64 {
        self.auth_flows
            + self.device_grants
            + self.pairings
            + self.sessions
            + self.limit_snapshots
            + self.audit
            + self.usage
            + self.push_thread_states
            + self.devices
            + self.machines
            + self.push_devices
            + self.vault_edits
    }
}

/// Rows one sweep statement touches at most.
const SWEEP_BATCH: i64 = 5_000;

/// Removed devices or computers one sweep statement deletes at most: each
/// delete cascades into several tables, so these batches are smaller.
const REVOKED_SWEEP_BATCH: i64 = 500;

/// The relay's Postgres handle.
#[derive(Clone, Debug)]
pub struct Store {
    pub(crate) pool: PgPool,
    relinked: std::sync::Arc<Relinked>,
    hellos: std::sync::Arc<HelloBatches>,
    new_sign_ins: std::sync::Arc<NewSignIns>,
    revoked_families: std::sync::Arc<RevokedFamilies>,
}

/// One current socket per daemon may be waiting here. Its log writer
/// waits for completion before submitting another change of capability.
#[derive(Debug)]
struct HelloReport {
    machine: Uuid,
    daemon: Uuid,
    enabled: bool,
    done: tokio::sync::oneshot::Sender<bool>,
}

#[derive(Debug, Default)]
struct HelloBatches(std::sync::Mutex<std::collections::HashMap<Uuid, Vec<HelloReport>>>);

impl HelloBatches {
    // An entry, even empty, means a worker is running for this account.
    fn enqueue(&self, user: Uuid, report: HelloReport) -> bool {
        let mut pending = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let start = !pending.contains_key(&user);
        pending.entry(user).or_default().push(report);
        start
    }

    fn next(&self, user: Uuid) -> Option<Vec<HelloReport>> {
        let mut pending = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let batch = pending.get_mut(&user)?;
        if batch.is_empty() {
            pending.remove(&user);
            return None;
        }
        Some(std::mem::take(batch))
    }
}

/// Session families revoked in a committed transaction, waiting for the
/// relay to close the sockets opened under them (ADR-218). Drained like
/// [`Relinked`], so no revocation path has to know about the hub.
#[derive(Debug, Default)]
pub struct RevokedFamilies {
    families: std::sync::Mutex<std::collections::BTreeSet<Uuid>>,
    wake: tokio::sync::Notify,
}

impl RevokedFamilies {
    fn mark(&self, family_id: Uuid) {
        self.families
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(family_id);
        self.wake.notify_one();
    }

    /// The families revoked since the last call, waiting until there is one.
    pub async fn next(&self) -> Vec<Uuid> {
        loop {
            let batch: Vec<Uuid> = std::mem::take(
                &mut *self
                    .families
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            )
            .into_iter()
            .collect();
            if !batch.is_empty() {
                return batch;
            }
            self.wake.notified().await;
        }
    }
}

/// Machines whose account links changed in a committed transaction, waiting
/// for their daemon to be sent a fresh snapshot (ADR-097).
///
/// Every path that changes who may be linked marks the machines it changed
/// after its commit: sign-in, sign-out, refresh reuse, revocation, the
/// retention sweep and a daemon's hello. One relay task drains the set and
/// resyncs each daemon, so no path has to know about the hub.
#[derive(Debug, Default)]
pub struct Relinked {
    machines: std::sync::Mutex<std::collections::BTreeSet<Uuid>>,
    wake: tokio::sync::Notify,
}

impl Relinked {
    fn mark(&self, machines: impl IntoIterator<Item = Uuid>) {
        let mut set = self
            .machines
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let before = set.len();
        set.extend(machines);
        if set.len() > before {
            drop(set);
            self.wake.notify_one();
        }
    }

    /// The machines marked since the last call, waiting until there is one.
    pub async fn next(&self) -> Vec<Uuid> {
        loop {
            let batch: Vec<Uuid> = std::mem::take(
                &mut *self
                    .machines
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            )
            .into_iter()
            .collect();
            if !batch.is_empty() {
                return batch;
            }
            self.wake.notified().await;
        }
    }
}

impl Store {
    /// Connects and applies migrations.
    pub async fn connect(config: &Config) -> Result<Self> {
        let mut options: sqlx::postgres::PgConnectOptions =
            config.database_url.parse().map_err(|error| {
                AppError::unavailable(
                    "database_unavailable",
                    format!("the Postgres URL is not valid: {error}"),
                )
            })?;
        if config.database_statement_timeout_secs > 0 {
            // Set for every pooled connection at start-up, so a hung query
            // gives its connection back instead of pinning it (ADR-127).
            options = options.options([(
                "statement_timeout",
                format!("{}s", config.database_statement_timeout_secs),
            )]);
        }
        let pool = PgPoolOptions::new()
            .max_connections(config.database_max_connections.max(1))
            .acquire_timeout(std::time::Duration::from_secs(10))
            .connect_with(options)
            .await
            .map_err(|error| {
                AppError::unavailable(
                    "database_unavailable",
                    format!("could not connect to Postgres: {error}"),
                )
            })?;
        let store = Self::from_pool(pool);
        store.migrate().await?;
        Ok(store)
    }

    /// Builds a store from an existing pool (tests).
    pub fn from_pool(pool: PgPool) -> Self {
        Self {
            pool,
            relinked: std::sync::Arc::default(),
            hellos: Default::default(),
            new_sign_ins: std::sync::Arc::default(),
            revoked_families: std::sync::Arc::default(),
        }
    }

    /// Session families just revoked; see [`RevokedFamilies`].
    pub fn revoked_families(&self) -> &RevokedFamilies {
        &self.revoked_families
    }

    /// Machines whose account links changed; see [`Relinked`].
    pub fn relinked(&self) -> &Relinked {
        &self.relinked
    }

    /// Devices that just signed in to an account with other devices; see
    /// [`NewSignIns`].
    pub fn new_sign_ins(&self) -> &NewSignIns {
        &self.new_sign_ins
    }

    /// The underlying pool.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Applies embedded migrations.
    pub async fn migrate(&self) -> Result<()> {
        let mut connection = self.pool.acquire().await?;
        // An index build on a large table may take longer than the pool's
        // statement timeout; migrations run without one.
        sqlx::query("SET statement_timeout = 0")
            .execute(&mut *connection)
            .await?;
        let result = sqlx::migrate!("./migrations")
            .run(&mut *connection)
            .await
            .map_err(|error| AppError::internal(format!("migration failed: {error}")));
        // Back to the connection's start-up value before the pool reuses it.
        sqlx::query("RESET statement_timeout")
            .execute(&mut *connection)
            .await
            .ok();
        result
    }

    /// Liveness of the database.
    pub async fn ping(&self) -> bool {
        sqlx::query("SELECT 1").execute(&self.pool).await.is_ok()
    }

    /// Finds a user.
    pub async fn user(&self, id: Uuid) -> Result<UserRow> {
        sqlx::query_as::<_, UserRow>(
            "SELECT id, email, display_name, avatar_url, created_at, require_device_approval,
                    library_sync, library_sync_revision
             FROM users WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| AppError::not_found("user_not_found", "user does not exist"))
    }

    /// Deletes an account and everything Connect keeps for it (ADR-068).
    ///
    /// One transaction. The user row is locked first, so a refresh, usage
    /// upload or push registration racing this call waits on its foreign key
    /// and then fails instead of writing a row for an account that is gone.
    ///
    /// Most rows go by `ON DELETE CASCADE` from `users`: identities, machines
    /// (and their hosts, addresses, host switches, device links, pairings and
    /// limit snapshots), devices, sessions, presence, encrypted secrets, usage,
    /// skill sync, push devices and push thread states. Three tables only
    /// `SET NULL` or have no user column, so their rows are deleted here
    /// first: `audit_log` (its metadata names devices), `device_authorizations`
    /// (device and machine names, a sealed refresh token) and the `auth_flows`
    /// started with one of the account's device keys.
    pub async fn delete_account(&self, user_id: Uuid) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let found: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM users WHERE id = $1 FOR UPDATE")
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
        if found.is_none() {
            tx.rollback().await.ok();
            return Err(AppError::not_found("user_not_found", "user does not exist"));
        }
        sqlx::query(
            "DELETE FROM audit_log
             WHERE user_id = $1
                OR actor_device_id IN (SELECT id FROM devices WHERE user_id = $1)",
        )
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM device_authorizations
             WHERE user_id = $1
                OR device_id IN (SELECT id FROM devices WHERE user_id = $1)
                OR proof_public_key IN (SELECT proof_public_key FROM devices WHERE user_id = $1)",
        )
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM auth_flows
             WHERE proof_public_key IN (SELECT proof_public_key FROM devices WHERE user_id = $1)",
        )
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Deletes rows that no longer do anything (ADR-070): login flows, device
    /// grants and unclaimed pairings that expired before `expired_before`,
    /// refresh sessions whose token expired before it, and account-limit
    /// snapshots older than `limits_before`. Audit and usage rows go only when
    /// the operator sets a retention window, which arrives as `audit_before`
    /// and `usage_before`.
    pub async fn sweep_expired(
        &self,
        expired_before: DateTime<Utc>,
        limits_before: DateTime<Utc>,
        audit_before: Option<DateTime<Utc>>,
        usage_before: Option<DateTime<Utc>>,
    ) -> Result<SweepCounts> {
        let delete = |sql: &'static str, before: DateTime<Utc>| async move {
            sqlx::query(sql)
                .bind(before)
                .execute(&self.pool)
                .await
                .map(|done| done.rows_affected())
        };
        let mut counts = SweepCounts {
            auth_flows: delete(
                "DELETE FROM auth_flows WHERE expires_at < $1",
                expired_before,
            )
            .await?,
            // A grant holds a sealed refresh token until it expires; once it
            // has, nothing can redeem it.
            device_grants: delete(
                "DELETE FROM device_authorizations WHERE expires_at < $1",
                expired_before,
            )
            .await?,
            // A claimed pairing is the record of a live link and stays until
            // the device is revoked; the rest are dead codes.
            pairings: delete(
                "DELETE FROM pairings WHERE state <> 'claimed' AND expires_at < $1",
                expired_before,
            )
            .await?,
            // An expired refresh token is refused whether or not its row
            // exists, so the row (with its IP and user agent) has no use left.
            sessions: self
                .in_batches(
                    "WITH picked AS (
                         SELECT id FROM sessions WHERE expires_at < $1 LIMIT $2),
                     done AS (
                         DELETE FROM sessions AS s USING picked
                         WHERE s.id = picked.id AND s.expires_at < $1
                         RETURNING 1)
                     SELECT (SELECT count(*) FROM picked), (SELECT count(*) FROM done)",
                    expired_before,
                )
                .await?,
            limit_snapshots: delete(
                "DELETE FROM account_limit_snapshots WHERE received_at < $1",
                limits_before,
            )
            .await?,
            audit: 0,
            usage: 0,
            tombstoned_sessions: 0,
            push_thread_states: 0,
            devices: 0,
            machines: 0,
            push_devices: 0,
            vault_edits: 0,
        };
        if let Some(before) = audit_before {
            // Batched: the first sweep after the 90-day default arrived may
            // find a long history (ADR-127).
            counts.audit = self
                .in_batches(
                    "WITH picked AS (
                         SELECT id FROM audit_log WHERE at < $1 LIMIT $2),
                     done AS (
                         DELETE FROM audit_log AS a USING picked
                         WHERE a.id = picked.id AND a.at < $1
                         RETURNING 1)
                     SELECT (SELECT count(*) FROM picked), (SELECT count(*) FROM done)",
                    before,
                )
                .await?;
        }
        if let Some(before) = usage_before {
            counts.usage = self
                .in_batches(
                    "WITH picked AS (
                         SELECT id FROM usage_events WHERE ts < $1 LIMIT $2),
                     done AS (
                         DELETE FROM usage_events AS u USING picked
                         WHERE u.id = picked.id AND u.ts < $1
                         RETURNING 1)
                     SELECT (SELECT count(*) FROM picked), (SELECT count(*) FROM done)",
                    before,
                )
                .await?;
        }
        // An account link lasts only while its device holds a live session
        // (ADR-097). Sessions that ran out since the last sweep take their
        // account links with them, and their daemons are told.
        let stale: Vec<Uuid> = sqlx::query_scalar(&format!(
            "SELECT DISTINCT m.user_id FROM machine_devices md
             JOIN machines m ON m.id = md.machine_id
             WHERE md.origin = 'account' AND NOT {LINK_IN_EFFECT}"
        ))
        .fetch_all(&self.pool)
        .await?;
        for user_id in stale {
            self.reconcile_account_links(user_id).await?;
        }
        Ok(counts)
    }

    /// Slims rotated refresh-token rows to a tombstone (ADR-127).
    ///
    /// Every refresh rotates the token and keeps the old row so a replay can
    /// be recognised: inside the grace window it gets the same successor back,
    /// after it the whole family is revoked (ADR-011). That check needs only
    /// the row's hash, family and expiry, and must keep working for as long
    /// as the old token itself would be accepted, so the row stays until its
    /// own `expires_at` (the expiry sweep then deletes it). Past the grace,
    /// the sealed successor token, the IP address and the user agent have no
    /// use and are cleared.
    pub async fn tombstone_rotated_sessions(&self, before: DateTime<Utc>) -> Result<u64> {
        self.in_batches(
            "WITH picked AS (
                 SELECT id FROM sessions
                 WHERE rotated_at IS NOT NULL AND rotated_at < $1
                   AND (successor_secret IS NOT NULL OR ip IS NOT NULL OR user_agent IS NOT NULL)
                 LIMIT $2),
             done AS (
                 UPDATE sessions AS s
                 SET successor_secret = NULL, ip = NULL, user_agent = NULL
                 FROM picked WHERE s.id = picked.id
                 RETURNING 1)
             SELECT (SELECT count(*) FROM picked), (SELECT count(*) FROM done)",
            before,
        )
        .await
    }

    /// Runs a batched sweep over rows before `$1` until it is done, so the
    /// first sweep of a large backlog is many short statements, each well
    /// inside the statement timeout, instead of one long one that is
    /// cancelled every time.
    ///
    /// Each statement picks up to `$2` rows and changes them, returning how
    /// many it picked and how many it changed. It may change fewer than it
    /// picked (a row deleted with its account, or refreshed, while the sweep
    /// waited for it), so only a pick short of a full batch ends the sweep:
    /// every picked row has left the set either way, so the set shrinks each
    /// round and the sweep ends.
    async fn in_batches(&self, sql: &'static str, before: DateTime<Utc>) -> Result<u64> {
        self.in_batches_of(sql, before, SWEEP_BATCH).await
    }

    /// [`Store::in_batches`] with its own batch size, for rows whose delete
    /// cascades into many other tables.
    async fn in_batches_of(
        &self,
        sql: &'static str,
        before: DateTime<Utc>,
        batch: i64,
    ) -> Result<u64> {
        let mut total = 0;
        loop {
            let (picked, changed): (i64, i64) = sqlx::query_as(sql)
                .bind(before)
                .bind(batch)
                .fetch_one(&self.pool)
                .await?;
            total += changed.max(0) as u64;
            if picked < batch {
                return Ok(total);
            }
        }
    }

    /// Deletes devices removed (revoked) before `before`, and then computers
    /// that no live or recently removed device names any more (ADR-218).
    ///
    /// A removed device can sign nothing and reach nothing, but its row kept
    /// its name, its keys and, through cascades, its pairings and presence
    /// for good. Deleting it cascades to every row that only described it;
    /// audit rows keep their entry with the actor cleared. A computer goes
    /// only once every device that names it (its daemon, its desktop app, any
    /// device on it) is gone or was removed before `before`, and it was made
    /// before `before` too, so a computer that is still enrolling is never
    /// touched. Returns `(devices, machines)` deleted.
    pub async fn sweep_revoked_devices(&self, before: DateTime<Utc>) -> Result<(u64, u64)> {
        // Small batches: each device's delete cascades into several tables.
        let devices = self
            .in_batches_of(
                "WITH picked AS (
                     SELECT id FROM devices WHERE revoked_at < $1 LIMIT $2),
                 done AS (
                     DELETE FROM devices AS d USING picked
                     WHERE d.id = picked.id AND d.revoked_at < $1
                     RETURNING 1)
                 SELECT (SELECT count(*) FROM picked), (SELECT count(*) FROM done)",
                before,
                REVOKED_SWEEP_BATCH,
            )
            .await?;
        let machines = self.sweep_orphan_machines(before).await?;
        Ok((devices, machines))
    }

    /// Deletes computers that no live or recently removed device names, made
    /// before `before` (ADR-218).
    ///
    /// A daemon coming back reclaims its computer by name in a transaction
    /// that holds the machine row (`attach_daemon_machine`), then points its
    /// device at it. One statement that picked and deleted orphans could see
    /// the computer as an orphan, wait for that transaction, and still delete
    /// it after it committed, because the statement's check kept its old
    /// snapshot: the live daemon then lost its computer, hosts and links.
    /// Here each batch locks its candidates with `SKIP LOCKED`, so a computer
    /// being reclaimed is left for the next sweep, and a second statement with
    /// a fresh snapshot checks again before deleting. A device that points at
    /// a locked computer has to wait for this transaction (its foreign key
    /// takes a share lock), so none can appear unseen. A reclaim that waits
    /// for a computer this sweep deletes finds none and makes a new one.
    async fn sweep_orphan_machines(&self, before: DateTime<Utc>) -> Result<u64> {
        const ORPHAN: &str = "NOT EXISTS (
            SELECT 1 FROM devices d
            WHERE (d.machine_id = m.id OR d.host_machine_id = m.id
                   OR d.id = m.daemon_device_id)
              AND (d.revoked_at IS NULL OR d.revoked_at >= $1))";
        let mut total = 0;
        loop {
            let mut tx = self.pool.begin().await?;
            let picked: Vec<Uuid> = sqlx::query_scalar(&format!(
                "SELECT m.id FROM machines m
                 WHERE m.created_at < $1 AND {ORPHAN}
                 ORDER BY m.id LIMIT $2
                 FOR UPDATE OF m SKIP LOCKED"
            ))
            .bind(before)
            .bind(REVOKED_SWEEP_BATCH)
            .fetch_all(&mut *tx)
            .await?;
            if picked.is_empty() {
                tx.rollback().await?;
                return Ok(total);
            }
            let deleted = sqlx::query(&format!(
                "DELETE FROM machines m WHERE m.id = ANY($2) AND {ORPHAN}"
            ))
            .bind(before)
            .bind(&picked)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            tx.commit().await?;
            total += deleted;
            if (picked.len() as i64) < REVOKED_SWEEP_BATCH {
                return Ok(total);
            }
        }
    }

    /// Deletes push registrations no alert can use (ADR-218): those whose
    /// device is removed or gone, or whose token the provider kept refusing
    /// (marked dead, ADR-219), at any age, and, when `stale_before` is
    /// set, those the app has not renewed since then. Alerts already skip the
    /// first kind (`push_devices`); the rows only kept a token for good.
    pub async fn sweep_push_devices(&self, stale_before: Option<DateTime<Utc>>) -> Result<u64> {
        let mut removed = self
            .in_batches(
                "WITH picked AS (
                     SELECT p.id FROM push_devices p
                     WHERE p.updated_at < $1
                       AND (p.dead_at IS NOT NULL OR NOT EXISTS (
                           SELECT 1 FROM devices d
                           WHERE d.id::text = p.device_id AND d.revoked_at IS NULL))
                     LIMIT $2),
                 done AS (
                     DELETE FROM push_devices AS p USING picked
                     WHERE p.id = picked.id
                       AND (p.dead_at IS NOT NULL OR NOT EXISTS (
                           SELECT 1 FROM devices d
                           WHERE d.id::text = p.device_id AND d.revoked_at IS NULL))
                     RETURNING 1)
                 SELECT (SELECT count(*) FROM picked), (SELECT count(*) FROM done)",
                Utc::now(),
            )
            .await?;
        if let Some(before) = stale_before {
            // Checked again on the row being deleted: a phone that renewed
            // while the sweep waited keeps its registration.
            removed += self
                .in_batches(
                    "WITH picked AS (
                         SELECT id FROM push_devices WHERE updated_at < $1 LIMIT $2),
                     done AS (
                         DELETE FROM push_devices AS p USING picked
                         WHERE p.id = picked.id AND p.updated_at < $1
                         RETURNING 1)
                     SELECT (SELECT count(*) FROM picked), (SELECT count(*) FROM done)",
                    before,
                )
                .await?;
        }
        Ok(removed)
    }

    /// Deletes push de-duplication rows not touched since `before`. A
    /// transition that old is never sent again, so its row guards nothing.
    pub async fn sweep_push_thread_states(&self, before: DateTime<Utc>) -> Result<u64> {
        // The age is checked again on the row being deleted: a state
        // refreshed while the sweep waited for it is kept.
        self.in_batches(
            "WITH picked AS (
                 SELECT user_id, thread_id FROM push_thread_states
                 WHERE updated_at < $1 LIMIT $2),
             done AS (
                 DELETE FROM push_thread_states AS p USING picked
                 WHERE p.user_id = picked.user_id AND p.thread_id = picked.thread_id
                   AND p.updated_at < $1
                 RETURNING 1)
             SELECT (SELECT count(*) FROM picked), (SELECT count(*) FROM done)",
            before,
        )
        .await
    }

    /// Upserts the identity and device for a successful login.
    #[allow(clippy::too_many_arguments)]
    pub async fn complete_login(
        &self,
        provider_id: &str,
        issuer: &str,
        subject: &str,
        email: Option<&str>,
        email_verified: bool,
        display_name: Option<&str>,
        avatar_url: Option<&str>,
        claims: serde_json::Value,
        new_device: NewDevice,
    ) -> Result<(UserRow, DeviceRow)> {
        let mut tx = self.pool.begin().await?;

        let existing = sqlx::query_as::<_, IdentityRow>(
            "SELECT id, user_id, provider_id, issuer, subject, email, email_verified
             FROM identities WHERE issuer = $1 AND subject = $2 FOR UPDATE",
        )
        .bind(issuer)
        .bind(subject)
        .fetch_optional(&mut *tx)
        .await?;

        let user = match existing {
            Some(identity) => {
                sqlx::query(
                    "UPDATE identities SET email = $2, email_verified = $3, claims = $4,
                     updated_at = now() WHERE id = $1",
                )
                .bind(identity.id)
                .bind(email)
                .bind(email_verified)
                .bind(&claims)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "UPDATE users SET email = COALESCE($2, email),
                     display_name = COALESCE($3, display_name),
                     avatar_url = COALESCE($4, avatar_url), updated_at = now()
                     WHERE id = $1",
                )
                .bind(identity.user_id)
                .bind(email)
                .bind(display_name)
                .bind(avatar_url)
                .execute(&mut *tx)
                .await?;
                self.user_in_tx(&mut tx, identity.user_id).await?
            }
            None => {
                let user_id = Uuid::now_v7();
                sqlx::query(
                    "INSERT INTO users (id, email, display_name, avatar_url)
                     VALUES ($1, $2, $3, $4)",
                )
                .bind(user_id)
                .bind(email)
                .bind(display_name)
                .bind(avatar_url)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO identities
                     (id, user_id, provider_id, issuer, subject, email, email_verified, claims)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
                )
                .bind(Uuid::now_v7())
                .bind(user_id)
                .bind(provider_id)
                .bind(issuer)
                .bind(subject)
                .bind(email)
                .bind(email_verified)
                .bind(&claims)
                .execute(&mut *tx)
                .await?;
                self.user_in_tx(&mut tx, user_id).await?
            }
        };
        let _ = provider_id;

        // An account that already has devices hears about a new one, and may
        // ask for it to be approved first (ADR-121). A key it already knows
        // signing in again is not new.
        let known: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM devices WHERE proof_public_key = $1)")
                .bind(&new_device.proof_public_key)
                .fetch_one(&mut *tx)
                .await?;
        let had_devices: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM devices WHERE user_id = $1 AND revoked_at IS NULL
             AND NOT EXISTS (SELECT 1 FROM device_approvals a WHERE a.device_id = devices.id))",
        )
        .bind(user.id)
        .fetch_one(&mut *tx)
        .await?;
        let require: bool =
            sqlx::query_scalar("SELECT require_device_approval FROM users WHERE id = $1")
                .bind(user.id)
                .fetch_one(&mut *tx)
                .await?;

        let (device, mut relinked) = register_device_in(&mut tx, user.id, &new_device).await?;
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM device_approvals WHERE device_id = $1)",
        )
        .bind(device.id)
        .fetch_one(&mut *tx)
        .await?;
        // A device still waiting that signs in again gets a fresh code.
        let approval_code = if (require && had_devices && !known) || waiting {
            let code = approval_code();
            sqlx::query(
                "INSERT INTO device_approvals (device_id, user_id, code, expires_at)
                 VALUES ($1, $2, $3, now() + make_interval(mins => $4))
                 ON CONFLICT (device_id) DO UPDATE
                 SET code = EXCLUDED.code, expires_at = EXCLUDED.expires_at",
            )
            .bind(device.id)
            .bind(user.id)
            .bind(&code)
            .bind(DEVICE_APPROVAL_TTL_MINUTES as i32)
            .execute(&mut *tx)
            .await?;
            // A computer's enrolment linked it before the row existed.
            relinked.extend(reconcile_account_links_in(&mut tx, user.id).await?);
            Some(code)
        } else {
            None
        };
        tx.commit().await?;
        self.relinked.mark(relinked);
        if had_devices && (!known || approval_code.is_some()) {
            self.new_sign_ins.push(NewSignIn {
                user_id: user.id,
                device_id: device.id,
                name: device.name.clone(),
                kind: device.kind.clone(),
                approval_code,
            });
        }
        Ok((user, device))
    }

    /// The waiting device's approval, if it has one.
    pub async fn pending_approval(&self, device_id: Uuid) -> Result<Option<PendingApproval>> {
        Ok(sqlx::query_as::<_, PendingApproval>(
            "SELECT device_id, code, expires_at FROM device_approvals WHERE device_id = $1",
        )
        .bind(device_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// Every device of the account waiting for approval.
    pub async fn pending_approvals(&self, user_id: Uuid) -> Result<Vec<PendingApproval>> {
        Ok(sqlx::query_as::<_, PendingApproval>(
            "SELECT device_id, code, expires_at FROM device_approvals WHERE user_id = $1",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Lets a waiting device in (ADR-121). Fails with `approval_not_found`
    /// when the device is not waiting (already approved, removed, expired, or
    /// another account's).
    pub async fn approve_waiting_device(&self, user_id: Uuid, device_id: Uuid) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        lock_account_links(&mut tx, user_id).await?;
        let removed = sqlx::query(
            "DELETE FROM device_approvals
             WHERE device_id = $1 AND user_id = $2 AND expires_at > now()",
        )
        .bind(device_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if removed == 0 {
            return Err(AppError::not_found(
                "approval_not_found",
                "that device is not waiting for approval",
            ));
        }
        let relinked = reconcile_account_links_locked(&mut tx, user_id).await?;
        tx.commit().await?;
        self.relinked.mark(relinked);
        Ok(())
    }

    /// Whether the account asks for new devices to be approved (ADR-121).
    pub async fn require_device_approval(&self, user_id: Uuid) -> Result<bool> {
        Ok(
            sqlx::query_scalar("SELECT require_device_approval FROM users WHERE id = $1")
                .bind(user_id)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    /// Turns the account's "Sync skills and MCP servers" switch on or off
    /// (ADR-135), moving its revision on, and returns what is stored. The
    /// row lock this takes waits for every skill write still checking the
    /// switch ([`Self::library_sync_gate_in`]), and every one after it sees
    /// the new revision: no skill write commits after an off is stored.
    pub async fn set_library_sync(&self, user_id: Uuid, on: bool) -> Result<(bool, i64)> {
        sqlx::query_as::<_, (bool, i64)>(
            "UPDATE users
                SET library_sync = $2, library_sync_revision = library_sync_revision + 1,
                    updated_at = now()
              WHERE id = $1
          RETURNING library_sync, library_sync_revision",
        )
        .bind(user_id)
        .bind(on)
        .fetch_one(&self.pool)
        .await
        .map_err(Into::into)
    }

    /// The account's sync switch and its revision as stored now (ADR-135).
    pub async fn library_sync(&self, user_id: Uuid) -> Result<(bool, i64)> {
        sqlx::query_as::<_, (bool, i64)>(
            "SELECT library_sync, library_sync_revision FROM users WHERE id = $1",
        )
        .bind(user_id)
        .fetch_one(&self.pool)
        .await
        .map_err(Into::into)
    }

    /// Inside a skill write's transaction: refuses it unless the account's
    /// sync switch is on, at `revision` when the daemon sent one (an older
    /// daemon sends none, and only on/off counts). `FOR SHARE` holds the
    /// user row until the write commits, so a switch write waits for it,
    /// and one already committed is what this reads (ADR-135).
    pub async fn library_sync_gate_in(
        tx: &mut Transaction<'_, Postgres>,
        user_id: Uuid,
        revision: Option<i64>,
    ) -> Result<()> {
        let (on, stored) = sqlx::query_as::<_, (bool, i64)>(
            "SELECT library_sync, library_sync_revision FROM users WHERE id = $1 FOR SHARE",
        )
        .bind(user_id)
        .fetch_one(&mut **tx)
        .await?;
        if on && revision.is_none_or(|revision| revision == stored) {
            Ok(())
        } else {
            Err(library_sync_refused())
        }
    }

    /// Turns the account's approval setting on or off.
    pub async fn set_require_device_approval(&self, user_id: Uuid, on: bool) -> Result<()> {
        sqlx::query(
            "UPDATE users SET require_device_approval = $2, updated_at = now() WHERE id = $1",
        )
        .bind(user_id)
        .bind(on)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Removes every device whose approval lapsed; returns them with the
    /// machines whose daemons must be told.
    pub async fn remove_lapsed_approvals(&self) -> Result<Vec<(Uuid, Vec<Uuid>)>> {
        let lapsed: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT user_id, device_id FROM device_approvals WHERE expires_at <= now()",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut removed = Vec::new();
        for (user_id, device_id) in lapsed {
            let machines = self.revoke_device(user_id, device_id).await?;
            removed.push((device_id, machines));
        }
        Ok(removed)
    }

    /// The pending, unexpired computer sign-in whose code is `user_code`
    /// (ADR-121), compared as [`user_codes_match`] does: ignoring case,
    /// dashes and spaces.
    pub async fn pending_daemon_grant_by_code(
        &self,
        user_code: &str,
    ) -> Result<Option<DeviceGrantRow>> {
        let code = normalized_user_code(user_code);
        if code.is_empty() {
            return Ok(None);
        }
        let grant = sqlx::query_as::<_, DeviceGrantRow>(
            "SELECT id, provider_id, device_code, user_code, verification_uri,
             verification_uri_complete, interval_secs, expires_at, status, device_kind,
             device_name, proof_public_key, noise_static_public_key, platform, machine_name,
             user_id, device_id, session_id, refresh_ciphertext, last_polled_at
             FROM device_authorizations
             WHERE status = 'pending' AND device_kind = 'daemon' AND expires_at > now()
               AND upper(translate(user_code, '- ', '')) = $1
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(code)
        .fetch_optional(&self.pool)
        .await?;
        Ok(grant)
    }

    /// Approves a pending daemon grant for an already signed-in user, with no
    /// OIDC profile (ADR-096): the desktop's own session vouches for the
    /// account.
    ///
    /// Everything happens in one transaction under a row lock on the grant,
    /// so two approvals, or an approval racing the provider's, cannot both
    /// register the device: the second sees the grant approved. The daemon's
    /// next `device/poll` collects the tokens exactly as after a provider
    /// approval. An approval repeated by the same account answers with the
    /// device it already registered.
    pub async fn approve_grant_for_user(
        &self,
        config: &Config,
        envelope: &Envelope,
        grant_id: Uuid,
        user_code: &str,
        approver: GrantApprover,
    ) -> Result<DeviceRow> {
        let GrantApprover {
            user_id,
            device_id: approver_device_id,
            on_this_computer: approver_on_this_computer,
        } = approver;
        let mut tx = self.pool.begin().await?;
        let grant = sqlx::query_as::<_, DeviceGrantRow>(
            "SELECT id, provider_id, device_code, user_code, verification_uri,
             verification_uri_complete, interval_secs, expires_at, status, device_kind,
             device_name, proof_public_key, noise_static_public_key, platform, machine_name,
             user_id, device_id, session_id, refresh_ciphertext, last_polled_at
             FROM device_authorizations WHERE id = $1 FOR UPDATE",
        )
        .bind(grant_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| AppError::not_found("grant_not_found", "device grant does not exist"))?;

        // The code is checked first and in constant time, so a wrong guess
        // learns nothing about the grant's state.
        if !user_codes_match(&grant.user_code, user_code) {
            return Err(AppError::forbidden(
                "grant_code_mismatch",
                "the code does not match this device grant",
            ));
        }
        if grant.device_kind != ConnectDeviceKind::Daemon.as_str() {
            return Err(AppError::forbidden(
                "grant_not_daemon",
                "only a computer's sign-in can be approved this way",
            ));
        }
        match grant.status.as_str() {
            "pending" => {}
            "approved" => {
                return match (grant.user_id, grant.device_id) {
                    (Some(owner), Some(device_id)) if owner == user_id => {
                        let device = self.device_in_tx(&mut tx, device_id).await?;
                        if approver_on_this_computer {
                            set_host_machine_in(&mut tx, user_id, approver_device_id, &device)
                                .await?;
                        }
                        tx.commit().await?;
                        Ok(device)
                    }
                    _ => Err(AppError::conflict(
                        "grant_already_approved",
                        "this device grant was already approved",
                    )),
                };
            }
            "denied" => {
                return Err(AppError::conflict(
                    "grant_denied",
                    "this device grant was denied",
                ));
            }
            _ => {
                return Err(AppError::conflict(
                    "grant_expired",
                    "this device grant expired",
                ));
            }
        }
        if grant.expires_at <= Utc::now() {
            return Err(AppError::conflict(
                "grant_expired",
                "this device grant expired",
            ));
        }

        let new_device = NewDevice {
            kind: ConnectDeviceKind::Daemon,
            name: grant.device_name.clone(),
            proof_public_key: grant.proof_public_key.clone(),
            noise_static_public_key: grant.noise_static_public_key.clone(),
            platform: grant.platform.clone(),
            machine_name: grant.machine_name.clone(),
        };
        // A revoked key is named as such whoever owned it, so the daemon
        // replaces its key; a live key held by another account is refused
        // by the registration below.
        let revoked: Option<bool> = sqlx::query_scalar(
            "SELECT revoked_at IS NOT NULL FROM devices WHERE proof_public_key = $1",
        )
        .bind(&grant.proof_public_key)
        .fetch_optional(&mut *tx)
        .await?;
        if revoked == Some(true) {
            return Err(revoked_key_error());
        }
        // A key rein-connect has never seen is a new device on the account
        // (ADR-121), whoever approved it.
        let new_key = revoked.is_none();
        let (device, mut relinked) = register_device_in(&mut tx, user_id, &new_device).await?;
        let (session, refresh) =
            insert_session(&mut *tx, config, user_id, device.id, None, None).await?;
        relinked.extend(reconcile_account_links_in(&mut tx, user_id).await?);
        let aad = format!("grant:{}", grant.id);
        let sealed = envelope.seal_str(&refresh, aad.as_bytes())?;
        let ciphertext =
            serde_json::to_vec(&sealed).map_err(|_| AppError::internal("seal grant refresh"))?;
        sqlx::query(
            "UPDATE device_authorizations SET status = 'approved', user_id = $2,
             device_id = $3, session_id = $4, refresh_ciphertext = $5, updated_at = now()
             WHERE id = $1",
        )
        .bind(grant.id)
        .bind(user_id)
        .bind(device.id)
        .bind(session.id)
        .bind(&ciphertext)
        .execute(&mut *tx)
        .await?;
        // Only the desktop app approving its own computer's sign-in (ADR-096)
        // says where it runs. A phone approving a headless computer by its
        // code (ADR-121) runs somewhere else.
        if approver_on_this_computer {
            set_host_machine_in(&mut tx, user_id, approver_device_id, &device).await?;
        }
        tx.commit().await?;
        self.relinked.mark(relinked);
        // A computer approved by its code is the case the device-code risk
        // names: someone talked into approving another person's code. The
        // account's other devices hear of it as of any new sign-in
        // (ADR-121). The desktop app approving the daemon on its own
        // computer (ADR-096) needs no alert: the app's own sign-in raised
        // one already, and the grant came from the daemon it reaches over
        // loopback.
        if new_key && !approver_on_this_computer {
            self.new_sign_ins.push(NewSignIn {
                user_id,
                device_id: device.id,
                name: device.name.clone(),
                kind: device.kind.clone(),
                approval_code: None,
            });
        }
        Ok(device)
    }

    async fn user_in_tx(&self, tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Result<UserRow> {
        sqlx::query_as::<_, UserRow>(
            "SELECT id, email, display_name, avatar_url, created_at FROM users WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(Into::into)
    }

    async fn device_in_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        id: Uuid,
    ) -> Result<DeviceRow> {
        sqlx::query_as::<_, DeviceRow>(
            "SELECT id, user_id, machine_id, kind, name, proof_public_key,
             noise_static_public_key, platform, last_seen, revoked_at, created_at
             FROM devices WHERE id = $1",
        )
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(Into::into)
    }

    /// Looks up a device.
    pub async fn device(&self, id: Uuid) -> Result<DeviceRow> {
        sqlx::query_as::<_, DeviceRow>(
            "SELECT id, user_id, machine_id, kind, name, proof_public_key,
             noise_static_public_key, platform, last_seen, revoked_at, created_at
             FROM devices WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| AppError::not_found("device_not_found", "device does not exist"))
    }

    /// Lists a user's devices.
    pub async fn devices(&self, user_id: Uuid) -> Result<Vec<DeviceRow>> {
        Ok(sqlx::query_as::<_, DeviceRow>(
            "SELECT id, user_id, machine_id, kind, name, proof_public_key,
             noise_static_public_key, platform, last_seen, revoked_at, created_at,
             host_machine_id
             FROM devices WHERE user_id = $1 ORDER BY created_at ASC",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Renames a device the user owns.
    pub async fn rename_device(
        &self,
        user_id: Uuid,
        device_id: Uuid,
        name: &str,
    ) -> Result<DeviceRow> {
        let name = name.trim();
        if name.is_empty() || name.len() > 120 {
            return Err(AppError::bad_request(
                "invalid_device_name",
                "device name must be 1-120 characters",
            ));
        }
        let row = sqlx::query_as::<_, DeviceRow>(
            "UPDATE devices SET name = $3, name_set_by_person = true
             WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL
             RETURNING id, user_id, machine_id, kind, name, proof_public_key,
             noise_static_public_key, platform, last_seen, revoked_at, created_at,
             host_machine_id",
        )
        .bind(device_id)
        .bind(user_id)
        .bind(name)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| AppError::not_found("device_not_found", "device does not exist"))?;
        Ok(row)
    }

    /// Whether this device has been revoked.
    pub async fn device_is_revoked(&self, device_id: Uuid) -> Result<bool> {
        device_revoked_in(&self.pool, device_id).await
    }

    /// Whether this proof key belongs to a revoked device.
    ///
    /// Sign-in start asks this so a client holding a revoked key is told before
    /// the person goes through the provider, not after. Completion still
    /// refuses the key on its own, so this is only the early answer.
    pub async fn proof_key_revoked(&self, proof_public_key: &[u8]) -> Result<bool> {
        let revoked: Option<bool> = sqlx::query_scalar(
            "SELECT revoked_at IS NOT NULL FROM devices WHERE proof_public_key = $1",
        )
        .bind(proof_public_key)
        .fetch_optional(&self.pool)
        .await?;
        Ok(revoked.unwrap_or(false))
    }

    /// Revokes a device, its sessions and every pairing. Returns the machines
    /// whose daemons must be told.
    ///
    /// The device's push registrations are deleted in the same transaction: a
    /// lost phone that is revoked from the desktop must stop receiving thread
    /// titles at once, not at its next sign-out.
    pub async fn revoke_device(&self, user_id: Uuid, device_id: Uuid) -> Result<Vec<Uuid>> {
        Ok(self
            .revoke_computer(user_id, RemovalTarget::Device(device_id))
            .await?
            .revoked
            .into_iter()
            .flat_map(|(_, machines)| machines)
            .collect())
    }

    /// Revokes a device the way a person removes it from a device list
    /// (ADR-100), and returns every device revoked with the machines whose
    /// daemons must be told about each.
    ///
    /// A computer's daemon takes the desktop app that runs on that computer
    /// with it (`host_machine_id`): removing the computer removes both of its
    /// credentials, in one transaction. Revoking the desktop app alone (its
    /// own sign-out, or a row without a daemon) leaves the daemon signed in,
    /// as ADR-096 says for signing the app out.
    pub async fn revoke_computer(
        &self,
        user_id: Uuid,
        target: RemovalTarget,
    ) -> Result<AccountRemoval> {
        let mut tx = self.pool.begin().await?;
        // The account-link lock comes before any row lock, as everywhere.
        lock_account_links(&mut tx, user_id).await?;
        let mut revoked = Vec::new();
        let host_machine = match target {
            RemovalTarget::Device(device_id) | RemovalTarget::PreviousInstallation(device_id) => {
                // Lock the machine before the device, as a rename does. An
                // old install can still name a machine with a new daemon.
                let machine = sqlx::query_scalar::<_, Uuid>(
                    "SELECT id FROM machines WHERE daemon_device_id = $1 AND user_id = $2 FOR UPDATE",
                )
                .bind(device_id)
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
                if machine.is_some() && matches!(target, RemovalTarget::PreviousInstallation(_)) {
                    return Err(AppError::conflict(
                        "machine_changed",
                        "This installation is current again. Refresh the list before removing it.",
                    ));
                }
                revoked.push((
                    device_id,
                    revoke_device_in(&mut tx, user_id, device_id).await?,
                ));
                machine
            }
            RemovalTarget::Machine(machine_id, expected) => {
                // Older removals left machines with a revoked or missing daemon.
                // Lock against a reinstall reclaiming the name during removal.
                let daemon: Option<Uuid> = sqlx::query_scalar(
                    "SELECT daemon_device_id FROM machines WHERE id = $1 AND user_id = $2 FOR UPDATE",
                )
                .bind(machine_id)
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| AppError::not_found("machine_not_found", "machine does not exist"))?;
                if daemon != expected {
                    return Err(AppError::conflict(
                        "machine_changed",
                        "This computer has changed. Refresh the list before removing it.",
                    ));
                }
                if let Some(id) = daemon
                    && !device_revoked_in(&mut *tx, id).await?
                {
                    revoked.push((id, revoke_device_in(&mut tx, user_id, id).await?));
                }
                Some(machine_id)
            }
        };
        if let Some(machine_id) = host_machine {
            let apps: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM devices
                 WHERE host_machine_id = $1 AND user_id = $2 AND kind = 'desktop'
                 AND revoked_at IS NULL ORDER BY id FOR UPDATE",
            )
            .bind(machine_id)
            .bind(user_id)
            .fetch_all(&mut *tx)
            .await?;
            for app in apps {
                revoked.push((app, revoke_device_in(&mut tx, user_id, app).await?));
            }
            // Hosts, addresses, pairings and account links cascade with the
            // machine. Revoked device rows remain for the normal retention period.
            sqlx::query("DELETE FROM machines WHERE id = $1 AND user_id = $2")
                .bind(machine_id)
                .bind(user_id)
                .execute(&mut *tx)
                .await?;
        }
        let relinked = reconcile_account_links_locked(&mut tx, user_id).await?;
        tx.commit().await?;
        self.relinked.mark(relinked);
        Ok(AccountRemoval {
            machine_id: host_machine,
            revoked,
        })
    }

    /// Whether a device and the session it signed in with are both still
    /// live: neither revoked, and the session still exists. A relay socket
    /// re-checks this once it is registered (ADR-127).
    pub async fn credential_live(&self, device_id: Uuid, session_id: Uuid) -> Result<bool> {
        let live: Option<bool> = sqlx::query_scalar(
            "SELECT d.revoked_at IS NULL AND s.revoked_at IS NULL
             FROM devices d JOIN sessions s ON s.device_id = d.id
             WHERE d.id = $1 AND s.id = $2",
        )
        .bind(device_id)
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(live.unwrap_or(false))
    }

    /// Which of `families` are still live: some row of the family is neither
    /// revoked nor run out, and its device is not removed. One query for a
    /// whole batch of relay sockets (ADR-218).
    ///
    /// Rotation leaves every earlier row of a family unrevoked until it runs
    /// out, so a family refreshed every ten minutes has thousands of rows
    /// that match. Each family is therefore asked with `EXISTS`, which stops
    /// at its first live row (through `sessions_family_idx`), instead of
    /// collecting every matching row and reducing them.
    pub async fn live_families(
        &self,
        families: &[Uuid],
    ) -> Result<std::collections::HashSet<Uuid>> {
        if families.is_empty() {
            return Ok(std::collections::HashSet::new());
        }
        let live: Vec<Uuid> = sqlx::query_scalar(
            "SELECT f.id FROM unnest($1::uuid[]) AS f(id)
             WHERE EXISTS (
                 SELECT 1 FROM sessions s JOIN devices d ON d.id = s.device_id
                 WHERE s.family_id = f.id
                   AND s.revoked_at IS NULL AND s.expires_at > now()
                   AND d.revoked_at IS NULL)",
        )
        .bind(families)
        .fetch_all(&self.pool)
        .await?;
        Ok(live.into_iter().collect())
    }

    /// Records the name and platform an app reports for its device on a token
    /// refresh (ADR-100), unless a person renamed it. A blank or over-long
    /// name changes nothing; a daemon's name is its machine's and never
    /// changes here.
    pub async fn report_device_name(
        &self,
        device_id: Uuid,
        name: Option<&str>,
        platform: Option<&str>,
    ) -> Result<()> {
        let name = name
            .map(str::trim)
            .filter(|name| !name.is_empty() && name.len() <= 120);
        let platform = platform
            .map(str::trim)
            .filter(|platform| !platform.is_empty() && platform.len() <= 32);
        if name.is_none() && platform.is_none() {
            return Ok(());
        }
        sqlx::query(
            "UPDATE devices SET
             name = CASE WHEN name_set_by_person OR $2::text IS NULL THEN name ELSE $2 END,
             platform = COALESCE($3, platform)
             WHERE id = $1 AND kind <> 'daemon' AND revoked_at IS NULL",
        )
        .bind(device_id)
        .bind(name)
        .bind(platform)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Records the computer a desktop app's own local daemon says it is
    /// signed in as (ADR-100), reported on a token refresh, so an app and a
    /// computer that signed in before ADR-100 are grouped without a new
    /// sign-in. Only for a live `desktop` device, and only for a machine of
    /// the same account whose daemon is live; anything else changes nothing.
    /// It grants nothing: rein-connect can't see where the app runs, so a
    /// wrong report only groups the app with that computer, and removing
    /// that computer removes the app too.
    pub async fn report_host_machine(&self, device_id: Uuid, machine_id: &str) -> Result<()> {
        let Ok(machine_id) = Uuid::parse_str(machine_id.trim()) else {
            return Ok(());
        };
        sqlx::query(
            "UPDATE devices d SET host_machine_id = m.id
             FROM machines m JOIN devices daemon ON daemon.id = m.daemon_device_id
             WHERE d.id = $1 AND d.kind = 'desktop' AND d.revoked_at IS NULL
             AND m.id = $2 AND m.user_id = d.user_id AND daemon.revoked_at IS NULL
             AND d.host_machine_id IS DISTINCT FROM m.id",
        )
        .bind(device_id)
        .bind(machine_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Registers or rotates one install's push token.
    ///
    /// A token names one install on the push provider's side, so a token seen
    /// on another row is that install's stale binding and is removed first.
    /// The upsert is keyed by `(user_id, device_id)`: registering again
    /// replaces the token instead of creating a second deliverable row.
    /// `finished` is whether the phone is alerted when a turn completes
    /// and `clears` whether its build can remove a thread's notification
    /// quietly (ADR-269).
    #[allow(clippy::too_many_arguments)]
    pub async fn register_push_device(
        &self,
        user_id: Uuid,
        device_id: &str,
        token: &str,
        platform: &str,
        package_name: Option<&str>,
        app_version: Option<&str>,
        finished: bool,
        clears: bool,
    ) -> Result<PushDeviceRow> {
        if device_id.trim().is_empty() || token.trim().is_empty() {
            return Err(AppError::bad_request(
                "push_device_invalid",
                "device_id and token must not be empty",
            ));
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "DELETE FROM push_devices WHERE token = $1 AND NOT (user_id = $2 AND device_id = $3)",
        )
        .bind(token)
        .bind(user_id)
        .bind(device_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "DELETE FROM push_devices WHERE user_id = $1 AND device_id = $2 AND token <> $3",
        )
        .bind(user_id)
        .bind(device_id)
        .bind(token)
        .execute(&mut *tx)
        .await?;
        let row = sqlx::query_as::<_, PushDeviceRow>(
            "INSERT INTO push_devices
             (id, user_id, device_id, token, platform, package_name, app_version, finished,
              clears)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
             ON CONFLICT (user_id, device_id) DO UPDATE SET
                 token = $4, platform = $5, package_name = $6, app_version = $7, finished = $8,
                 clears = $9, updated_at = now(), token_strikes = 0, first_strike_at = NULL, dead_at = NULL
             RETURNING id, user_id, device_id, token, platform, package_name, app_version,
                       created_at, updated_at, token_strikes, finished, clears",
        )
        .bind(Uuid::now_v7())
        .bind(user_id)
        .bind(device_id)
        .bind(token)
        .bind(platform)
        .bind(package_name)
        .bind(app_version)
        .bind(finished)
        .bind(clears)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(row)
    }

    /// Removes one install's registration; missing rows are not an error.
    pub async fn deregister_push_device(&self, user_id: Uuid, device_id: &str) -> Result<bool> {
        let removed = sqlx::query("DELETE FROM push_devices WHERE user_id = $1 AND device_id = $2")
            .bind(user_id)
            .bind(device_id)
            .execute(&self.pool)
            .await?
            .rows_affected();
        Ok(removed > 0)
    }

    /// Removes a registration whose token the provider reported as
    /// unregistered or unknown.
    ///
    /// Only the registration version that was sent (`version`, its
    /// `updated_at` then) goes: an answer that arrives after the phone
    /// registered again, with the same token or a new one, never removes the
    /// newer registration.
    pub async fn delete_push_device_version(
        &self,
        id: Uuid,
        version: DateTime<Utc>,
    ) -> Result<bool> {
        let removed = sqlx::query("DELETE FROM push_devices WHERE id = $1 AND updated_at = $2")
            .bind(id)
            .bind(version)
            .execute(&self.pool)
            .await?
            .rows_affected();
        Ok(removed > 0)
    }

    /// Every install registered by one account.
    ///
    /// A device whose `revoked_at` is set never receives an alert even if a
    /// registration row survived (revocation deletes it; this is the second
    /// line of defence). A registration marked dead (ADR-219) gets none
    /// either.
    pub async fn push_devices(&self, user_id: Uuid) -> Result<Vec<PushDeviceRow>> {
        Ok(sqlx::query_as::<_, PushDeviceRow>(
            "SELECT p.id, p.user_id, p.device_id, p.token, p.platform, p.package_name,
                    p.app_version, p.created_at, p.updated_at, p.token_strikes, p.finished,
                    p.clears
             FROM push_devices p
             JOIN devices d ON d.id::text = p.device_id
             WHERE p.user_id = $1 AND d.revoked_at IS NULL AND p.dead_at IS NULL
             ORDER BY p.created_at",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// One install's registration, when it exists and can still get alerts.
    ///
    /// A registration marked dead (ADR-219) is not reported as registered:
    /// it gets no alerts, so the phone must register again.
    pub async fn push_device(
        &self,
        user_id: Uuid,
        device_id: &str,
    ) -> Result<Option<PushDeviceRow>> {
        Ok(sqlx::query_as::<_, PushDeviceRow>(
            "SELECT id, user_id, device_id, token, platform, package_name, app_version,
                    created_at, updated_at, token_strikes, finished, clears
             FROM push_devices WHERE user_id = $1 AND device_id = $2 AND dead_at IS NULL",
        )
        .bind(user_id)
        .bind(device_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    /// [`Self::claim_push_transition`] for a relay with no push outbox: a
    /// transition seen once is never delivered again.
    pub async fn claim_push_thread_state(
        &self,
        user_id: Uuid,
        thread_id: &str,
        state: &str,
        transition: &str,
    ) -> Result<bool> {
        self.claim_push_transition(user_id, thread_id, state, transition, false, None)
            .await
    }

    /// Claims one activity transition for a thread.
    ///
    /// Returns true when this transition has not been seen before, or, for a
    /// `durable` relay (one with a push outbox, ADR-219), when it was seen but
    /// its alerts were never written to the outbox: a replay of it is then
    /// delivered again. The insert/update is one statement, so two relays or
    /// two retries of the same frame cannot both claim it. A later transition
    /// carries a different id even when its state repeats, so a thread alerts
    /// again in the same state.
    ///
    /// The row is also the thread's latest state for superseding: a waiting
    /// alert is sent only while its transition is still the thread's latest
    /// (a finish: its latest finish), so recording a newer one here, before
    /// the account's delivery worker sees it, already cancels the older alert.
    ///
    /// `hold_finish` names the relay process that will write this transition's
    /// alert when it is a finish (ADR-219, amended 2026-12-21). The finish is
    /// then marked pending in the same statement, so the thread's later
    /// alerts, even ones another relay writes first, wait for it
    /// ([`PUSH_FINISH_HOLD`] at most). A finish nobody will write (stale, or
    /// no outbox) clears an older mark, which it replaces.
    pub async fn claim_push_transition(
        &self,
        user_id: Uuid,
        thread_id: &str,
        state: &str,
        transition: &str,
        durable: bool,
        hold_finish: Option<Uuid>,
    ) -> Result<bool> {
        let claimed: Option<bool> = sqlx::query_scalar(
            "INSERT INTO push_thread_states
                 (user_id, thread_id, state, transition, updated_at, delivered,
                  finished_transition, finish_pending_at, finish_pending_by)
             VALUES ($1, $2, $3, $4, now(), NOT $5,
                     CASE WHEN $3 IN ('completed', 'failed') THEN $4 END,
                     CASE WHEN $3 IN ('completed', 'failed') AND $6::uuid IS NOT NULL
                          THEN now() END,
                     CASE WHEN $3 IN ('completed', 'failed') THEN $6::uuid END)
             ON CONFLICT (user_id, thread_id) DO UPDATE
                 SET state = excluded.state, transition = excluded.transition,
                     updated_at = now(), delivered = excluded.delivered,
                     finished_transition = COALESCE(excluded.finished_transition,
                                                    push_thread_states.finished_transition),
                     finish_pending_at = CASE WHEN excluded.finished_transition IS NULL
                                              THEN push_thread_states.finish_pending_at
                                              ELSE excluded.finish_pending_at END,
                     finish_pending_by = CASE WHEN excluded.finished_transition IS NULL
                                              THEN push_thread_states.finish_pending_by
                                              ELSE excluded.finish_pending_by END
                 WHERE push_thread_states.transition <> excluded.transition
                    OR ($5 AND NOT push_thread_states.delivered)
             RETURNING true",
        )
        .bind(user_id)
        .bind(thread_id)
        .bind(state)
        .bind(transition)
        .bind(durable)
        .bind(hold_finish)
        .fetch_optional(&self.pool)
        .await?;
        Ok(claimed.unwrap_or(false))
    }

    /// Writes one alert to the outbox, one sealed row per registration, before
    /// any of it is sent (ADR-219). Returns how many rows it kept.
    ///
    /// In the same transaction the alert's transitions are marked delivered on
    /// their baseline, so either both happen or neither does and a replay of
    /// the transition delivers it again. An alert all of whose transitions
    /// another delivery already wrote is not written twice, and an alert a
    /// newer state of its thread already replaced keeps no rows. The
    /// registrations are locked first, so one registration's rows are numbered
    /// in the order their transactions commit.
    ///
    /// It is safe to call again after an error (ADR-219, amended 2026-12-21):
    /// a row id already written is skipped, and an alert whose transitions are
    /// already marked delivered is not written twice.
    ///
    /// A finish a relay marked pending is cleared by that relay's own write of
    /// the finish or of anything later for its thread (it either went out or
    /// was replaced in that relay's memory). A finish written after other
    /// relays already queued the thread's later alerts moves those, still
    /// unsent, behind itself on each phone, so it keeps its place.
    pub async fn queue_push_alert(&self, alert: NewPushAlert<'_>) -> Result<usize> {
        let mut tx = self.pool.begin().await?;
        let registrations: Vec<Uuid> = alert.rows.iter().map(|row| row.push_device_id).collect();
        if !registrations.is_empty() {
            sqlx::query("SELECT id FROM push_devices WHERE id = ANY($1) ORDER BY id FOR UPDATE")
                .bind(&registrations)
                .execute(&mut *tx)
                .await?;
        }
        let (thread_ids, transitions, _) = member_columns(alert.members);
        if let Some(relay) = alert.relay
            && !alert.members.is_empty()
        {
            sqlx::query(
                "UPDATE push_thread_states s
                    SET finish_pending_at = NULL, finish_pending_by = NULL
                   FROM unnest($2::text[], $3::text[]) AS m(thread_id, transition)
                  WHERE s.user_id = $1 AND s.thread_id = m.thread_id
                    AND s.finish_pending_by = $4
                    AND (s.finished_transition = m.transition OR s.transition = m.transition)",
            )
            .bind(alert.user_id)
            .bind(&thread_ids)
            .bind(&transitions)
            .bind(relay)
            .execute(&mut *tx)
            .await?;
        }
        if !alert.members.is_empty() {
            let delivered: Vec<bool> = sqlx::query_scalar(
                "SELECT s.delivered FROM push_thread_states s
                 JOIN unnest($2::text[], $3::text[]) AS m(thread_id, transition)
                   ON s.thread_id = m.thread_id AND s.transition = m.transition
                 WHERE s.user_id = $1
                 ORDER BY s.thread_id
                 FOR UPDATE OF s",
            )
            .bind(alert.user_id)
            .bind(&thread_ids)
            .bind(&transitions)
            .fetch_all(&mut *tx)
            .await?;
            if delivered.len() == alert.members.len() && delivered.iter().all(|done| *done) {
                // A replay already went out through another delivery.
                tx.commit().await?;
                return Ok(0);
            }
            sqlx::query(
                "UPDATE push_thread_states s SET delivered = TRUE
                 FROM unnest($2::text[], $3::text[]) AS m(thread_id, transition)
                 WHERE s.user_id = $1 AND s.thread_id = m.thread_id
                   AND s.transition = m.transition AND NOT s.delivered",
            )
            .bind(alert.user_id)
            .bind(&thread_ids)
            .bind(&transitions)
            .execute(&mut *tx)
            .await?;
        }
        let mut ids = Vec::with_capacity(alert.rows.len());
        for row in &alert.rows {
            let (row_threads, row_transitions, row_machines) = member_columns(&row.members);
            let inserted = sqlx::query(
                "INSERT INTO push_outbox
                 (id, user_id, push_device_id, thread_key, kind, thread_ids, transitions,
                  machine_ids, dek_nonce, wrapped_dek, nonce, ciphertext, expires_at)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)
                 ON CONFLICT (id) DO NOTHING",
            )
            .bind(row.id)
            .bind(alert.user_id)
            .bind(row.push_device_id)
            .bind(&row.thread_key)
            .bind(alert.kind)
            .bind(&row_threads)
            .bind(&row_transitions)
            .bind(&row_machines)
            .bind(&row.sealed.dek_nonce)
            .bind(&row.sealed.wrapped_dek)
            .bind(&row.sealed.nonce)
            .bind(&row.sealed.ciphertext)
            .bind(alert.expires_at)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if inserted > 0 {
                ids.push(row.id);
            }
        }
        let mut kept = ids.len();
        if !ids.is_empty() {
            let dropped = sqlx::query(&format!(
                "DELETE FROM push_outbox o WHERE o.id = ANY($1)
                   AND (o.expires_at <= now() OR NOT {PUSH_OUTBOX_LIVE})"
            ))
            .bind(&ids)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            kept = kept.saturating_sub(dropped as usize);
        }
        if kept > 0 && alert.kind == "finished" && !thread_ids.is_empty() {
            // The thread's later alerts another relay wrote while this finish
            // was pending wait unsent; each goes behind it, in its old order.
            let later: Vec<Uuid> = sqlx::query_scalar(
                "SELECT o.id FROM push_outbox o
                  WHERE o.user_id = $1 AND o.push_device_id = ANY($2)
                    AND o.sending_until IS NULL AND o.id <> ALL($3)
                    AND o.thread_ids && $4::text[]
                  ORDER BY o.seq",
            )
            .bind(alert.user_id)
            .bind(&registrations)
            .bind(&ids)
            .bind(&thread_ids)
            .fetch_all(&mut *tx)
            .await?;
            for id in later {
                sqlx::query("UPDATE push_outbox SET seq = DEFAULT WHERE id = $1")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        tx.commit().await?;
        Ok(kept)
    }

    /// Takes up to `limit` alerts that may be sent now, marking each as being
    /// sent until `lease` from now (ADR-219).
    ///
    /// Each registration's alerts go one at a time and in order: only a
    /// registration's oldest row is taken, only once it is due, and never
    /// while another relay is sending it. Only registrations on `platforms`
    /// (those this relay has a sender for) are taken; the others' rows wait
    /// for a relay that can send them. `scope` limits it to one account.
    ///
    /// Each taken row is checked again as it is taken: unexpired, its
    /// registration still the account's, live and not dead, its device not
    /// removed, and its alert not replaced by a newer state of its thread or
    /// muted by switching its computer off. Rows that fail are deleted first,
    /// as are rows whose send started and never answered (the relay stopped
    /// mid-send, so the provider may have taken it): neither is sent again.
    /// That clean-up runs even when `platforms` is empty, so a relay with no
    /// sender still deletes expired rows (PRIVACY.md). A registration whose
    /// oldest row waits behind a pending finish ([`PUSH_OUTBOX_HELD`]) waits
    /// as a whole, which keeps its order.
    pub async fn claim_push_sends(
        &self,
        scope: Option<Uuid>,
        platforms: &[&str],
        lease: std::time::Duration,
        limit: i64,
    ) -> Result<Vec<PushRetryRow>> {
        sqlx::query(&format!(
            "DELETE FROM push_outbox o
             WHERE ($1::uuid IS NULL OR o.user_id = $1)
               AND (o.sending_until < now()
                    OR (o.sending_until IS NULL
                        AND (o.expires_at <= now() OR NOT {PUSH_OUTBOX_ELIGIBLE}
                             OR NOT {PUSH_OUTBOX_LIVE})))"
        ))
        .bind(scope)
        .execute(&self.pool)
        .await?;
        if limit <= 0 || platforms.is_empty() {
            return Ok(Vec::new());
        }
        let lease = Duration::from_std(lease).unwrap_or(Duration::seconds(60));
        let rows = sqlx::query(&format!(
            "WITH heads AS (
                 SELECT DISTINCT ON (o.push_device_id)
                        o.id, o.push_device_id, o.sending_until, o.next_attempt_at,
                        {PUSH_OUTBOX_HELD} AS held
                 FROM push_outbox o
                 WHERE ($1::uuid IS NULL OR o.user_id = $1)
                 ORDER BY o.push_device_id, o.seq),
             ready AS (
                 SELECT h.id FROM heads h
                 JOIN push_devices p ON p.id = h.push_device_id
                 WHERE h.sending_until IS NULL AND h.next_attempt_at <= now()
                   AND NOT h.held AND p.platform = ANY($2)
                 ORDER BY h.next_attempt_at
                 LIMIT $3)
             UPDATE push_outbox o
                SET sending_until = now() + $4::interval, attempts = o.attempts + 1
               FROM ready, push_devices p
              WHERE o.id = ready.id AND o.sending_until IS NULL
                AND p.id = o.push_device_id AND o.expires_at > now()
                AND {PUSH_OUTBOX_ELIGIBLE} AND {PUSH_OUTBOX_LIVE}
                AND NOT {PUSH_OUTBOX_HELD}
             RETURNING o.id, o.user_id, o.thread_key, o.kind, o.dek_nonce, o.wrapped_dek,
                       o.nonce, o.ciphertext, o.attempts, o.expires_at,
                       p.id AS p_id, p.user_id AS p_user_id, p.device_id, p.token, p.platform,
                       p.package_name, p.app_version, p.created_at, p.updated_at,
                       p.token_strikes, p.finished, p.clears"
        ))
        .bind(scope)
        .bind(platforms)
        .bind(limit)
        .bind(format!("{} milliseconds", lease.num_milliseconds().max(1)))
        .fetch_all(&self.pool)
        .await?;
        let mut claimed = Vec::with_capacity(rows.len());
        for row in rows {
            claimed.push(PushRetryRow {
                id: row.try_get("id")?,
                user_id: row.try_get("user_id")?,
                thread_key: row.try_get("thread_key")?,
                kind: row.try_get("kind")?,
                sealed: SealedSecret {
                    dek_nonce: row.try_get("dek_nonce")?,
                    wrapped_dek: row.try_get("wrapped_dek")?,
                    nonce: row.try_get("nonce")?,
                    ciphertext: row.try_get("ciphertext")?,
                },
                attempts: row.try_get("attempts")?,
                expires_at: row.try_get("expires_at")?,
                device: PushDeviceRow {
                    id: row.try_get("p_id")?,
                    user_id: row.try_get("p_user_id")?,
                    device_id: row.try_get("device_id")?,
                    token: row.try_get("token")?,
                    platform: row.try_get("platform")?,
                    package_name: row.try_get("package_name")?,
                    app_version: row.try_get("app_version")?,
                    created_at: row.try_get("created_at")?,
                    updated_at: row.try_get("updated_at")?,
                    token_strikes: row.try_get("token_strikes")?,
                    finished: row.try_get("finished")?,
                    clears: row.try_get("clears")?,
                },
            });
        }
        Ok(claimed)
    }

    /// Removes an alert from the outbox: delivered, given up, or replaced.
    pub async fn finish_push_send(&self, id: Uuid) -> Result<()> {
        sqlx::query("DELETE FROM push_outbox WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Puts a claimed alert back to wait until `next_attempt_at`, unless a
    /// newer state of its thread replaced it while it was being sent; then
    /// it is deleted. Returns whether it still waits.
    pub async fn reschedule_push_send(
        &self,
        id: Uuid,
        next_attempt_at: DateTime<Utc>,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        let kept = sqlx::query(&format!(
            "UPDATE push_outbox o SET sending_until = NULL, next_attempt_at = $2
             WHERE o.id = $1 AND o.expires_at > $2 AND {PUSH_OUTBOX_LIVE}"
        ))
        .bind(id)
        .bind(next_attempt_at)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            > 0;
        if !kept {
            sqlx::query("DELETE FROM push_outbox WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(kept)
    }

    /// When this relay should next look at the outbox: the earliest moment a
    /// registration's oldest row on one of `platforms` comes due, or, for a
    /// row being sent, when its lease runs out. A row waiting behind another
    /// relay's pending finish is due when that wait ends at the latest; the
    /// relay that writes the finish sends what follows it itself.
    pub async fn next_push_send_at(&self, platforms: &[&str]) -> Result<Option<DateTime<Utc>>> {
        if platforms.is_empty() {
            return Ok(None);
        }
        Ok(sqlx::query_scalar(&format!(
            "WITH heads AS (
                 SELECT DISTINCT ON (o.push_device_id)
                        o.push_device_id,
                        GREATEST(COALESCE(o.sending_until, o.next_attempt_at),
                                 {PUSH_OUTBOX_HELD_UNTIL}) AS at
                 FROM push_outbox o
                 ORDER BY o.push_device_id, o.seq)
             SELECT min(h.at) FROM heads h
             JOIN push_devices p ON p.id = h.push_device_id
             WHERE p.platform = ANY($1)"
        ))
        .bind(platforms)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Counts one refusal of a registration's token (ADR-219), and marks the
    /// registration dead once it has `strikes` of them spread over at least
    /// `span`. Returns whether it is dead now; a dead registration's waiting
    /// alerts are dropped with it.
    ///
    /// `version` is the registration's `updated_at` when the refused alert
    /// was sent: a phone that registered again since then has a fresh
    /// registration, which an old answer must not count against.
    pub async fn strike_push_device(
        &self,
        id: Uuid,
        version: DateTime<Utc>,
        strikes: i32,
        span: std::time::Duration,
    ) -> Result<bool> {
        let span = Duration::from_std(span).unwrap_or(Duration::days(1));
        let dead: Option<bool> = sqlx::query_scalar(
            "UPDATE push_devices SET
                 token_strikes = token_strikes + 1,
                 first_strike_at = COALESCE(first_strike_at, now()),
                 dead_at = CASE
                     WHEN dead_at IS NULL AND token_strikes + 1 >= $3
                          AND COALESCE(first_strike_at, now()) <= now() - $4::interval
                     THEN now() ELSE dead_at END
             WHERE id = $1 AND updated_at = $2
             RETURNING dead_at IS NOT NULL",
        )
        .bind(id)
        .bind(version)
        .bind(strikes)
        .bind(format!("{} milliseconds", span.num_milliseconds().max(0)))
        .fetch_optional(&self.pool)
        .await?;
        let dead = dead.unwrap_or(false);
        if dead {
            sqlx::query("DELETE FROM push_outbox WHERE push_device_id = $1")
                .bind(id)
                .execute(&self.pool)
                .await?;
        }
        Ok(dead)
    }

    /// Clears a registration's strikes, and a dead mark, once the provider
    /// took an alert for it: the token works. `version` is as for
    /// [`Self::strike_push_device`].
    pub async fn clear_push_strikes(&self, id: Uuid, version: DateTime<Utc>) -> Result<()> {
        sqlx::query(
            "UPDATE push_devices SET token_strikes = 0, first_strike_at = NULL, dead_at = NULL
             WHERE id = $1 AND updated_at = $2
               AND (token_strikes > 0 OR first_strike_at IS NOT NULL OR dead_at IS NOT NULL)",
        )
        .bind(id)
        .bind(version)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Marks a device seen.
    pub async fn touch_device(&self, device_id: Uuid) -> Result<()> {
        sqlx::query("UPDATE devices SET last_seen = now() WHERE id = $1")
            .bind(device_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Records or replaces a device's Noise static public key.
    pub async fn set_device_noise_key(&self, device_id: Uuid, key: &[u8]) -> Result<()> {
        sqlx::query("UPDATE devices SET noise_static_public_key = $2 WHERE id = $1")
            .bind(device_id)
            .bind(key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The scopes a device holds, as typed values.
    ///
    /// The device's pairing links decide the base, as before account links:
    /// a device paired with machines holds the union of the scopes on those
    /// links. A device with no pairing link holds everything, whatever kind it
    /// is: the account owner's phone, desktop, browser and daemon are not
    /// scope-limited until they are paired with fewer scopes (ADR-289). The
    /// scopes of its account links (ADR-097) are added to that base; they
    /// never take anything away.
    pub async fn device_scopes(&self, device_id: Uuid) -> Result<Vec<PairScope>> {
        device_scopes_in(&self.pool, device_id).await
    }

    /// Loads [`Self::device_scopes`] for many devices in one query.
    pub async fn device_scopes_batch(
        &self,
        devices: &[Uuid],
    ) -> Result<std::collections::HashMap<Uuid, Vec<PairScope>>> {
        if devices.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        let rows: Vec<(Uuid, Vec<String>, String)> = sqlx::query_as(
            "SELECT device_id, scopes, origin FROM machine_devices WHERE device_id = ANY($1)",
        )
        .bind(devices)
        .fetch_all(&self.pool)
        .await?;
        let mut by_device: std::collections::HashMap<Uuid, Vec<(Vec<String>, String)>> =
            std::collections::HashMap::with_capacity(devices.len());
        for (device_id, scopes, origin) in rows {
            by_device
                .entry(device_id)
                .or_default()
                .push((scopes, origin));
        }
        let mut out = std::collections::HashMap::with_capacity(devices.len());
        for &device_id in devices {
            let links = by_device.get(&device_id).map(Vec::as_slice).unwrap_or(&[]);
            out.insert(device_id, resolve_device_scopes(links));
        }
        Ok(out)
    }

    /// [`Self::device_scopes`] spelled for a token claim.
    pub async fn token_scopes(&self, device_id: Uuid) -> Result<Vec<String>> {
        Ok(scope_strings(&self.device_scopes(device_id).await?))
    }

    /// What a device may do on one machine.
    ///
    /// Machine-scoped actions are authorised against this, never against the
    /// union [`Self::device_scopes`] returns: admin on machine A must not let a
    /// device mint an admin pairing for machine B.
    ///
    /// - A device paired with the machine holds exactly its pairing's scopes.
    /// - A machine's own daemon holds every scope on its machine.
    /// - Otherwise the base is what the device held before account links: a
    ///   device paired only with *other* machines holds nothing here, and a
    ///   device paired with no machine holds every scope (the account owner's
    ///   devices are not scope-limited, whatever their kind).
    /// - An account link (ADR-097) adds its scopes to that base. It never
    ///   lowers it.
    pub async fn machine_scopes(
        &self,
        machine_id: Uuid,
        device_id: Uuid,
    ) -> Result<Vec<PairScope>> {
        let link: Option<(Vec<String>, String)> = sqlx::query_as(
            "SELECT scopes, origin FROM machine_devices WHERE machine_id = $1 AND device_id = $2",
        )
        .bind(machine_id)
        .bind(device_id)
        .fetch_optional(&self.pool)
        .await?;
        if let Some((scopes, origin)) = &link
            && origin != "account"
        {
            return Ok(PairScope::normalize(parse_scopes(scopes)));
        }
        let own: Option<Option<Uuid>> =
            sqlx::query_scalar("SELECT machine_id FROM devices WHERE id = $1")
                .bind(device_id)
                .fetch_optional(&self.pool)
                .await?;
        if own.flatten() == Some(machine_id) {
            return Ok(PairScope::ALL.to_vec());
        }
        let paired_elsewhere: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM machine_devices WHERE device_id = $1 AND origin <> 'account'",
        )
        .bind(device_id)
        .fetch_one(&self.pool)
        .await?;
        let mut scopes = if paired_elsewhere > 0 {
            Vec::new()
        } else {
            PairScope::DEFAULT.to_vec()
        };
        if let Some((account, _)) = &link {
            scopes.extend(parse_scopes(account));
        }
        Ok(PairScope::normalize(scopes))
    }

    /// Every machine a device is linked to, or runs. An account link counts
    /// only while the device holds a live session (ADR-097).
    pub async fn device_machines(&self, device_id: Uuid) -> Result<Vec<Uuid>> {
        let mut machines: Vec<Uuid> = sqlx::query_scalar(&format!(
            "SELECT md.machine_id FROM machine_devices md
             WHERE md.device_id = $1 AND {LINK_IN_EFFECT}"
        ))
        .bind(device_id)
        .fetch_all(&self.pool)
        .await?;
        let own: Option<Option<Uuid>> =
            sqlx::query_scalar("SELECT machine_id FROM devices WHERE id = $1")
                .bind(device_id)
                .fetch_optional(&self.pool)
                .await?;
        machines.extend(own.flatten());
        machines.sort_unstable();
        machines.dedup();
        Ok(machines)
    }

    /// The machine a pairing belongs to, for authorising its revocation.
    pub async fn pairing_machine(&self, user_id: Uuid, pairing_id: Uuid) -> Result<Uuid> {
        sqlx::query_scalar(
            "SELECT machine_id FROM pairings
             WHERE id = $1 AND machine_id IN (SELECT id FROM machines WHERE user_id = $2)",
        )
        .bind(pairing_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| {
            AppError::not_found(
                "pairing_not_found",
                "pairing does not exist or is not pending",
            )
        })
    }

    /// The scopes one machine link carries.
    pub async fn link_scopes(&self, machine_id: Uuid, device_id: Uuid) -> Result<Vec<PairScope>> {
        let row: Option<Vec<String>> = sqlx::query_scalar(
            "SELECT scopes FROM machine_devices WHERE machine_id = $1 AND device_id = $2",
        )
        .bind(machine_id)
        .bind(device_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|row| parse_scopes(&row)).unwrap_or_default())
    }

    /// The paired devices of a machine as wire records carrying link scopes.
    ///
    /// Every link is between devices of one account (a claim requires owning
    /// the machine, an account link is only written within the account). The
    /// records say the account vouches for them only when the machine's
    /// daemon said it understands that (ADR-097); an older daemon keeps the
    /// code comparison.
    ///
    /// One statement reads the whole list, so it is one consistent view of
    /// the database: a change that commits while it runs is either wholly in
    /// it or wholly in the next one (see [`crate::api::publish_devices`]).
    pub async fn paired_device_wires(&self, machine_id: Uuid) -> Result<Vec<ConnectDevice>> {
        let rows = sqlx::query_as::<_, LinkedDeviceRow>(&format!(
            "SELECT d.id, d.user_id, d.machine_id, d.kind, d.name, d.proof_public_key,
             d.noise_static_public_key, d.platform, d.last_seen, d.revoked_at, d.created_at,
             md.scopes, md.origin, m.account_links,
             (SELECT max(s.expires_at) FROM sessions s WHERE s.device_id = d.id
              AND s.revoked_at IS NULL AND s.expires_at > now()) AS session_expires_at
             FROM devices d
             JOIN machine_devices md ON md.device_id = d.id
             JOIN machines m ON m.id = md.machine_id
             WHERE md.machine_id = $1 AND d.revoked_at IS NULL AND {LINK_IN_EFFECT}
             ORDER BY d.created_at ASC"
        ))
        .bind(machine_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(LinkedDeviceRow::into_wire).collect())
    }

    /// Whether this machine's daemon said it admits devices the account
    /// vouches for (the `account_links` relay hello feature, ADR-097). The
    /// answer is kept while the machine is offline.
    pub async fn machine_account_links(&self, machine_id: Uuid) -> Result<bool> {
        Ok(
            sqlx::query_scalar("SELECT account_links FROM machines WHERE id = $1")
                .bind(machine_id)
                .fetch_optional(&self.pool)
                .await?
                .unwrap_or(false),
        )
    }

    /// The machines the account vouches for `device_id` on (ADR-097): an
    /// account link in effect, to a machine whose daemon said it admits
    /// such devices. A pairing link is not among them: its code is compared.
    pub async fn account_linked_machines(
        &self,
        device_id: Uuid,
    ) -> Result<std::collections::HashSet<Uuid>> {
        Ok(sqlx::query_scalar(&format!(
            "SELECT md.machine_id FROM machine_devices md
             JOIN machines m ON m.id = md.machine_id
             WHERE md.device_id = $1 AND md.origin = 'account' AND m.account_links
             AND {LINK_IN_EFFECT}"
        ))
        .bind(device_id)
        .fetch_all(&self.pool)
        .await?
        .into_iter()
        .collect())
    }

    /// Every machine `device_id` is linked to (or runs via `own_machine_id`),
    /// together with the subset the account vouches for (ADR-097), in one
    /// query.
    pub async fn device_machine_links(
        &self,
        device_id: Uuid,
        own_machine_id: Option<Uuid>,
    ) -> Result<(
        std::collections::HashSet<Uuid>,
        std::collections::HashSet<Uuid>,
    )> {
        let rows: Vec<(Uuid, bool)> = sqlx::query_as(&format!(
            "SELECT md.machine_id, (md.origin = 'account' AND m.account_links) AS vouched
             FROM machine_devices md
             JOIN machines m ON m.id = md.machine_id
             WHERE md.device_id = $1 AND {LINK_IN_EFFECT}"
        ))
        .bind(device_id)
        .fetch_all(&self.pool)
        .await?;
        let mut linked = std::collections::HashSet::with_capacity(rows.len() + 1);
        let mut vouched = std::collections::HashSet::new();
        for (machine_id, is_vouched) in rows {
            linked.insert(machine_id);
            if is_vouched {
                vouched.insert(machine_id);
            }
        }
        if let Some(own) = own_machine_id {
            linked.insert(own);
        }
        Ok((linked, vouched))
    }

    /// Records what a machine's daemon said about account links on its relay
    /// hello, and links or unlinks the account's devices to match, under the
    /// account's link lock. Returns whether the answer changed.
    pub async fn set_machine_account_links(&self, machine_id: Uuid, on: bool) -> Result<bool> {
        let Some((user, Some(daemon))) = sqlx::query_as::<_, (Uuid, Option<Uuid>)>(
            "SELECT user_id, daemon_device_id FROM machines WHERE id = $1",
        )
        .bind(machine_id)
        .fetch_optional(&self.pool)
        .await?
        else {
            return Ok(false);
        };
        self.record_hello(user, daemon, machine_id, on).await
    }

    /// One account checks out at most one connection for its hellos, even
    /// if many computers reconnect while another transaction holds its lock.
    pub(crate) async fn record_hello(
        &self,
        user: Uuid,
        daemon: Uuid,
        machine: Uuid,
        enabled: bool,
    ) -> Result<bool> {
        let (done, result) = tokio::sync::oneshot::channel();
        if self.hellos.enqueue(
            user,
            HelloReport {
                machine,
                daemon,
                enabled,
                done,
            },
        ) {
            let store = self.clone();
            tokio::spawn(async move {
                // Let a burst join this batch. Reports arriving during SQL
                // stay in the map for a fresh pass, even on failure.
                tokio::task::yield_now().await;
                while let Some(batch) = store.hellos.next(user) {
                    match store.commit_hellos(user, &batch).await {
                        Ok(changed) => {
                            for report in batch {
                                let _ = report.done.send(changed.contains(&report.machine));
                            }
                        }
                        Err(error) => {
                            tracing::warn!(%user, %error, "could not commit daemon hellos")
                        }
                    }
                }
            });
        }
        result.await.map_err(|_| {
            AppError::unavailable("hello_failed", "could not save account-link support")
        })
    }

    async fn commit_hellos(
        &self,
        user: Uuid,
        batch: &[HelloReport],
    ) -> Result<std::collections::HashSet<Uuid>> {
        let mut tx = self.pool.begin().await?;
        lock_account_links(&mut tx, user).await?;
        // Only the machine's current daemon may change its answer. Apply
        // the last report for each pair if repeated in the same batch.
        let changed: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE machines m SET account_links = r.enabled
             FROM (SELECT DISTINCT ON (machine, daemon) machine, daemon, enabled
                   FROM unnest($2::uuid[], $3::uuid[], $4::boolean[]) WITH ORDINALITY
                     AS reports(machine, daemon, enabled, ordinal)
                   ORDER BY machine, daemon, ordinal DESC) r
             WHERE m.user_id = $1 AND m.id = r.machine AND m.daemon_device_id = r.daemon
               AND m.account_links <> r.enabled
             RETURNING m.id",
        )
        .bind(user)
        .bind(batch.iter().map(|r| r.machine).collect::<Vec<_>>())
        .bind(batch.iter().map(|r| r.daemon).collect::<Vec<_>>())
        .bind(batch.iter().map(|r| r.enabled).collect::<Vec<_>>())
        .fetch_all(&mut *tx)
        .await?;
        // An unchanged capability still repairs missing or expired links.
        let relinked = reconcile_account_links_locked(&mut tx, user).await?;
        tx.commit().await?;
        self.relinked
            .mark(relinked.into_iter().chain(changed.iter().copied()));
        Ok(changed.into_iter().collect())
    }

    /// Brings an account's links in line with who is signed in, in a
    /// transaction of its own (ADR-097). For changes made outside a
    /// reconciling transaction: a sign-out, a refresh-reuse revocation, a
    /// recorded Noise key, the retention sweep.
    pub async fn reconcile_account_links(&self, user_id: Uuid) -> Result<Vec<Uuid>> {
        let mut tx = self.pool.begin().await?;
        let relinked = reconcile_account_links_in(&mut tx, user_id).await?;
        tx.commit().await?;
        self.relinked.mark(relinked.iter().copied());
        Ok(relinked)
    }

    /// Marks the machines `device_id` is account-linked to for a fresh list,
    /// after a change to its sessions committed (ADR-097): each list says
    /// when the link lapses, which a new, rotated or revoked session moves.
    ///
    /// Best effort: it runs after the session change committed, so a failed
    /// read must not turn a sign-in or rotation that succeeded into an error.
    /// The daemon keeps the expiry it was last told, and the next rotation,
    /// relist or sweep brings it up to date.
    async fn relist_account_links_of(&self, device_id: Uuid) {
        let machines: std::result::Result<Vec<Uuid>, sqlx::Error> = sqlx::query_scalar(
            "SELECT machine_id FROM machine_devices WHERE device_id = $1 AND origin = 'account'",
        )
        .bind(device_id)
        .fetch_all(&self.pool)
        .await;
        match machines {
            Ok(machines) => self.relinked.mark(machines),
            Err(error) => tracing::warn!(
                device = %device_id,
                %error,
                "could not list the computers to tell about a session change"
            ),
        }
    }

    /// Lists the live client devices paired with a machine.
    ///
    /// An account link counts only while its device holds a live session
    /// (ADR-097), so a session that expired before the next sweep is already
    /// left out of the daemon's snapshot.
    pub async fn paired_devices(&self, machine_id: Uuid) -> Result<Vec<DeviceRow>> {
        Ok(sqlx::query_as::<_, DeviceRow>(&format!(
            "SELECT d.id, d.user_id, d.machine_id, d.kind, d.name, d.proof_public_key,
             d.noise_static_public_key, d.platform, d.last_seen, d.revoked_at, d.created_at
             FROM devices d
             JOIN machine_devices md ON md.device_id = d.id
             WHERE md.machine_id = $1 AND d.revoked_at IS NULL AND {LINK_IN_EFFECT}
             ORDER BY d.created_at ASC"
        ))
        .bind(machine_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Authorises a relay `Open` in one database round-trip: checks that the
    /// machine exists, whether `device_id` may reach it, and whether the target
    /// (and optional calling daemon's own) machine host is enabled (ADR-178).
    pub async fn authorize_relay_open(
        &self,
        user_id: Uuid,
        device_id: Uuid,
        machine_id: Uuid,
        own_machine_id: Option<Uuid>,
    ) -> Result<RelayOpenAuth> {
        let row = sqlx::query_as::<_, RelayOpenAuth>(&format!(
            "SELECT
                 m.user_id,
                 m.daemon_device_id,
                 (
                     EXISTS (
                         SELECT 1 FROM machine_devices md
                         JOIN devices d ON d.id = md.device_id
                         WHERE md.machine_id = m.id AND md.device_id = $2 AND m.user_id = $3
                           AND d.user_id = $3 AND d.revoked_at IS NULL AND {LINK_IN_EFFECT}
                     ) OR EXISTS (
                         SELECT 1 FROM devices d
                         WHERE d.id = m.daemon_device_id AND m.user_id = $3 AND d.id = $2
                           AND d.revoked_at IS NULL
                     )
                 ) AS device_allowed,
                 COALESCE((
                     SELECT COALESCE(s.enabled, TRUE)
                     FROM machine_hosts h
                     LEFT JOIN machine_host_settings s
                       ON s.machine_id = h.machine_id AND s.name = h.name
                     WHERE h.machine_id = m.id
                     ORDER BY (h.kind = 'host') DESC, h.ordinal ASC, h.created_at ASC, h.id ASC
                     LIMIT 1
                 ), TRUE) AS target_enabled,
                 CASE WHEN $4::uuid IS NULL THEN TRUE ELSE COALESCE((
                     SELECT COALESCE(s.enabled, TRUE)
                     FROM machine_hosts h
                     LEFT JOIN machine_host_settings s
                       ON s.machine_id = h.machine_id AND s.name = h.name
                     WHERE h.machine_id = $4
                     ORDER BY (h.kind = 'host') DESC, h.ordinal ASC, h.created_at ASC, h.id ASC
                     LIMIT 1
                 ), TRUE) END AS own_enabled
             FROM machines m
             WHERE m.id = $1"
        ))
        .bind(machine_id)
        .bind(device_id)
        .bind(user_id)
        .bind(own_machine_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| AppError::not_found("machine_not_found", "machine does not exist"))?;
        Ok(row)
    }

    /// Checks that a client device may reach a machine.
    pub async fn device_may_reach(
        &self,
        user_id: Uuid,
        device_id: Uuid,
        machine_id: Uuid,
    ) -> Result<bool> {
        let allowed: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS (
                 SELECT 1 FROM machine_devices md
                 JOIN machines m ON m.id = md.machine_id
                 JOIN devices d ON d.id = md.device_id
                 WHERE md.machine_id = $1 AND md.device_id = $2 AND m.user_id = $3
                   AND d.user_id = $3 AND d.revoked_at IS NULL AND {LINK_IN_EFFECT}
             ) OR EXISTS (
                 SELECT 1 FROM machines m
                 JOIN devices d ON d.id = m.daemon_device_id
                 WHERE m.id = $1 AND m.user_id = $3 AND d.id = $2 AND d.revoked_at IS NULL
             )"
        ))
        .bind(machine_id)
        .bind(device_id)
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(allowed)
    }

    /// Finds a machine by id.
    pub async fn machine(&self, id: Uuid) -> Result<MachineRow> {
        sqlx::query_as::<_, MachineRow>(
            "SELECT id, user_id, name, daemon_device_id, created_at, updated_at
             FROM machines WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| AppError::not_found("machine_not_found", "machine does not exist"))
    }

    /// Renames a computer (ADR-141): its machine row and its daemon's device
    /// row, in one transaction, so every list of the account names it the
    /// same and a refused rename changes nothing. Both rein-connect routes
    /// that rename a computer (`PUT /v1/machines/{id}/name` and
    /// `PATCH /v1/devices/{id}` on its daemon's row) come here, and so share
    /// one rule, checked under the machine's row lock:
    ///
    /// - the machine belongs to `by`'s account (else `machine_not_found`);
    /// - `by` is an app a person signed in to (`desktop`, `mobile`, `web`) or
    ///   the computer's own daemon (else `machine_rename_forbidden`), never
    ///   another computer, whatever scopes it holds;
    /// - the name passes [`rein_protocol::normalize_computer_name`] (else
    ///   `invalid_machine_name`). No name names the computer after its
    ///   daemon's own host, the first host it reported.
    ///
    /// Returns `Ok(None)` when `target` is a device row that is not a live
    /// computer's daemon, which the caller renames as a plain device.
    pub async fn rename_computer(
        &self,
        by: &RenameBy,
        target: RenameTarget,
        name: Option<&str>,
    ) -> Result<Option<ComputerRenamed>> {
        let mut tx = self.pool.begin().await?;
        let machine_id = match target {
            RenameTarget::Machine(id) => id,
            RenameTarget::Device(device_id) => {
                let machine: Option<Uuid> = sqlx::query_scalar(
                    "SELECT m.id FROM devices d JOIN machines m ON m.daemon_device_id = d.id
                     WHERE d.id = $1 AND d.user_id = $2 AND m.user_id = $2
                       AND d.kind = 'daemon' AND d.revoked_at IS NULL",
                )
                .bind(device_id)
                .bind(by.user_id)
                .fetch_optional(&mut *tx)
                .await?;
                let Some(machine) = machine else {
                    return Ok(None);
                };
                machine
            }
        };
        // The computer rule applies only once the target is known to be a
        // computer: a plain device keeps its own rule in the caller.
        let name = rein_protocol::normalize_computer_name(name.unwrap_or_default())
            .map_err(|error| AppError::bad_request("invalid_machine_name", error.to_string()))?;
        let daemon: Option<(Option<Uuid>,)> = sqlx::query_as(
            "SELECT daemon_device_id FROM machines WHERE id = $1 AND user_id = $2 FOR UPDATE",
        )
        .bind(machine_id)
        .bind(by.user_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((daemon_device_id,)) = daemon else {
            return Err(AppError::not_found(
                "machine_not_found",
                "machine does not exist",
            ));
        };
        // Who is asking, read in the transaction rather than trusted from
        // the token: a revoked or moved device is refused.
        let caller: Option<(String, Option<Uuid>)> = sqlx::query_as(
            "SELECT kind, machine_id FROM devices
             WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL",
        )
        .bind(by.device_id)
        .bind(by.user_id)
        .fetch_optional(&mut *tx)
        .await?;
        // A daemon must be the machine's current daemon, not only point at
        // it: a daemon whose machine has since been taken by another sign-in
        // keeps its stale `machine_id`.
        let allowed = caller.is_some_and(|(kind, own_machine)| {
            matches!(kind.as_str(), "desktop" | "mobile" | "web")
                || (kind == "daemon"
                    && own_machine == Some(machine_id)
                    && daemon_device_id == Some(by.device_id))
        });
        if !allowed {
            return Err(AppError::forbidden(
                "machine_rename_forbidden",
                "only the computer itself or an app signed in to the account may rename it",
            ));
        }
        let name = match name {
            Some(name) => name,
            None => sqlx::query_scalar::<_, String>(
                "SELECT name FROM machine_hosts WHERE machine_id = $1
                 ORDER BY ordinal ASC, created_at ASC, id ASC LIMIT 1",
            )
            .bind(machine_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| {
                AppError::conflict(
                    "machine_host_unknown",
                    "the computer has not reported its host name yet",
                )
            })?,
        };
        sqlx::query("UPDATE machines SET name = $2, updated_at = now() WHERE id = $1")
            .bind(machine_id)
            .bind(&name)
            .execute(&mut *tx)
            .await?;
        let device = match daemon_device_id {
            Some(device_id) => {
                sqlx::query_as::<_, DeviceRow>(
                    "UPDATE devices SET name = $2, name_set_by_person = true
                     WHERE id = $1 AND revoked_at IS NULL
                     RETURNING id, user_id, machine_id, kind, name, proof_public_key,
                     noise_static_public_key, platform, last_seen, revoked_at, created_at,
                     host_machine_id",
                )
                .bind(device_id)
                .bind(&name)
                .fetch_optional(&mut *tx)
                .await?
            }
            None => None,
        };
        tx.commit().await?;
        Ok(Some(ComputerRenamed {
            machine_id,
            name,
            device,
        }))
    }

    /// Lists a user's machines with hosts. `online` is a snapshot of the relay
    /// hub's connected machines and when each connection opened, taken before
    /// this query.
    pub async fn machines(
        &self,
        user_id: Uuid,
        online: &std::collections::HashMap<Uuid, DateTime<Utc>>,
    ) -> Result<Vec<MachineSummary>> {
        #[derive(FromRow)]
        struct MachineListRow {
            id: Uuid,
            name: String,
            daemon_device_id: Option<Uuid>,
            last_seen: Option<DateTime<Utc>>,
            last_seen_at: Option<DateTime<Utc>>,
        }

        let rows = sqlx::query_as::<_, MachineListRow>(
            "SELECT m.id, m.name, m.daemon_device_id,
                    d.last_seen,
                    p.last_seen_at
             FROM machines m
             LEFT JOIN devices d ON d.id = m.daemon_device_id
             LEFT JOIN presence p ON p.device_id = m.daemon_device_id
             WHERE m.user_id = $1
             ORDER BY m.created_at ASC",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let machine_ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
        let host_rows = sqlx::query_as::<_, HostRow>(&format!(
            "SELECT {HOST_COLUMNS}
             WHERE h.machine_id = ANY($1)
             ORDER BY h.machine_id ASC, h.ordinal ASC, h.created_at ASC, h.id ASC"
        ))
        .bind(&machine_ids)
        .fetch_all(&self.pool)
        .await?;
        let mut hosts_by_machine: std::collections::HashMap<Uuid, Vec<MachineHost>> =
            std::collections::HashMap::with_capacity(rows.len());
        for host in &host_rows {
            hosts_by_machine
                .entry(host.machine_id)
                .or_default()
                .push(host.to_wire());
        }
        let addr_rows: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT machine_id, address FROM machine_addresses
             WHERE machine_id = ANY($1)
             ORDER BY machine_id ASC, ordinal ASC, address ASC",
        )
        .bind(&machine_ids)
        .fetch_all(&self.pool)
        .await?;
        let mut addrs_by_machine: std::collections::HashMap<Uuid, Vec<String>> =
            std::collections::HashMap::with_capacity(rows.len());
        for (machine_id, address) in addr_rows {
            addrs_by_machine
                .entry(machine_id)
                .or_default()
                .push(address);
        }
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let online_since = online.get(&row.id).copied();
            out.push(MachineSummary {
                id: row.id.to_string(),
                name: row.name,
                online: online_since.is_some(),
                last_seen: row.last_seen,
                last_seen_at: row.last_seen_at,
                online_since,
                daemon_device_id: row.daemon_device_id.map(|id| id.to_string()),
                hosts: hosts_by_machine.remove(&row.id).unwrap_or_default(),
                addresses: addrs_by_machine.remove(&row.id).unwrap_or_default(),
                account_trusted: false,
            });
        }
        Ok(out)
    }

    /// One statement keeps a daemon's identity, key, switches and addresses
    /// together even during a replacement. Aggregate each child list separately
    /// so addresses never multiply host rows.
    pub(crate) async fn peer_machines(
        &self,
        user_id: Uuid,
        online: &std::collections::HashMap<Uuid, DateTime<Utc>>,
    ) -> Result<(Vec<MachineSummary>, std::collections::HashMap<Uuid, String>)> {
        #[derive(FromRow)]
        struct PeerRow {
            id: Uuid,
            name: String,
            device_id: Uuid,
            noise_static_public_key: Option<Vec<u8>>,
            hosts: sqlx::types::Json<Vec<MachineHost>>,
            addresses: Vec<String>,
        }
        let rows = sqlx::query_as::<_, PeerRow>(
            "SELECT m.id, m.name, d.id AS device_id, d.noise_static_public_key,
                COALESCE((SELECT jsonb_agg(jsonb_build_object(
                    'id', h.id, 'name', h.name, 'kind', h.kind, 'distro', h.distro,
                    'enabled', COALESCE(s.enabled, TRUE)) ORDER BY h.ordinal, h.created_at, h.id)
                    FROM machine_hosts h LEFT JOIN machine_host_settings s
                      ON s.machine_id = h.machine_id AND s.name = h.name
                    WHERE h.machine_id = m.id), '[]'::jsonb) AS hosts,
                ARRAY(SELECT address FROM machine_addresses WHERE machine_id = m.id
                      ORDER BY ordinal, address) AS addresses
             FROM machines m JOIN devices d ON d.id = m.daemon_device_id
             WHERE m.user_id = $1 AND d.user_id = $1 AND d.machine_id = m.id
               AND d.kind = 'daemon' AND d.revoked_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM device_approvals a WHERE a.device_id = d.id)
             ORDER BY m.created_at",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?;
        let mut machines = Vec::with_capacity(rows.len());
        let mut keys = std::collections::HashMap::new();
        for row in rows {
            if let Some(key) = row.noise_static_public_key {
                keys.insert(row.device_id, b64(&key));
            }
            machines.push(MachineSummary {
                id: row.id.to_string(),
                name: row.name,
                online: online.contains_key(&row.id),
                last_seen: None,
                last_seen_at: None,
                online_since: None,
                daemon_device_id: Some(row.device_id.to_string()),
                hosts: row.hosts.0,
                addresses: row.addresses,
                account_trusted: false,
            });
        }
        Ok((machines, keys))
    }

    /// Advertised connection candidates for a machine, preferred first.
    pub async fn addresses(&self, machine_id: Uuid) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar::<_, String>(
            "SELECT address FROM machine_addresses
             WHERE machine_id = $1 ORDER BY ordinal ASC, address ASC",
        )
        .bind(machine_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Replaces the address list for a machine, preserving order, and says
    /// whether it changed. A daemon reports every minute and almost always the
    /// same list, which writes nothing.
    pub async fn replace_addresses(
        &self,
        machine_id: Uuid,
        addresses: &[String],
    ) -> Result<(Vec<String>, bool)> {
        let before = self.addresses(machine_id).await?;
        let reported = addresses
            .iter()
            .map(|address| address.trim())
            .filter(|address| !address.is_empty() && address.len() <= 512);
        if reported.eq(before.iter().map(String::as_str)) {
            return Ok((before, false));
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM machine_addresses WHERE machine_id = $1")
            .bind(machine_id)
            .execute(&mut *tx)
            .await?;
        for (ordinal, address) in addresses.iter().enumerate() {
            let address = address.trim();
            if address.is_empty() || address.len() > 512 {
                continue;
            }
            sqlx::query(
                "INSERT INTO machine_addresses (id, machine_id, address, ordinal)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (machine_id, address) DO UPDATE
                 SET ordinal = EXCLUDED.ordinal, updated_at = now()",
            )
            .bind(Uuid::now_v7())
            .bind(machine_id)
            .bind(address)
            .bind(ordinal as i32)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        let after = self.addresses(machine_id).await?;
        let changed = after != before;
        Ok((after, changed))
    }

    /// Hosts of a machine, in the order the daemon reported them.
    pub async fn hosts(&self, machine_id: Uuid) -> Result<Vec<HostRow>> {
        Ok(sqlx::query_as::<_, HostRow>(&format!(
            "SELECT {HOST_COLUMNS}
             WHERE h.machine_id = $1 ORDER BY h.ordinal ASC, h.created_at ASC, h.id ASC"
        ))
        .bind(machine_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Replaces the host list for a machine (daemons report WSL distros here).
    ///
    /// Hosts that are still listed keep their row and id; only the ones that
    /// left are deleted. The on/off switch lives in `machine_host_settings`,
    /// keyed by name, so neither a report nor a host that leaves and returns
    /// touches it (ADR-057).
    ///
    /// Also says whether the list changed. A daemon reports every minute and
    /// almost always the same hosts, which writes nothing.
    pub async fn replace_hosts(
        &self,
        machine_id: Uuid,
        hosts: &[(String, MachineHostKind, Option<String>)],
    ) -> Result<(Vec<HostRow>, bool)> {
        let before = self.hosts(machine_id).await?;
        let stored_as = |kind: &MachineHostKind| match kind {
            MachineHostKind::Host => "host",
            MachineHostKind::Wsl => "wsl",
        };
        if before.len() == hosts.len()
            && before.iter().zip(hosts).all(|(row, (name, kind, distro))| {
                row.name == *name && row.kind == stored_as(kind) && row.distro == *distro
            })
        {
            return Ok((before, false));
        }
        let names: Vec<String> = hosts.iter().map(|(name, _, _)| name.clone()).collect();
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM machine_hosts WHERE machine_id = $1 AND NOT (name = ANY($2))")
            .bind(machine_id)
            .bind(&names)
            .execute(&mut *tx)
            .await?;
        for (ordinal, (name, kind, distro)) in hosts.iter().enumerate() {
            let kind = stored_as(kind);
            sqlx::query(
                "INSERT INTO machine_hosts (id, machine_id, name, kind, distro, ordinal)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (machine_id, name) DO UPDATE
                 SET kind = EXCLUDED.kind, distro = EXCLUDED.distro,
                     ordinal = EXCLUDED.ordinal",
            )
            .bind(Uuid::now_v7())
            .bind(machine_id)
            .bind(name)
            .bind(kind)
            .bind(distro)
            .bind(i32::try_from(ordinal).unwrap_or(i32::MAX))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok((self.hosts(machine_id).await?, true))
    }

    /// Switches one host of a machine on or off (ADR-057).
    ///
    /// The caller has already checked that the machine is on the caller's
    /// account. A host id that is not one of this machine's rows is
    /// `host_not_found`, never a write against another machine.
    pub async fn set_host_enabled(
        &self,
        machine_id: Uuid,
        host_id: Uuid,
        enabled: bool,
    ) -> Result<HostRow> {
        let name: String =
            sqlx::query_scalar("SELECT name FROM machine_hosts WHERE id = $1 AND machine_id = $2")
                .bind(host_id)
                .bind(machine_id)
                .fetch_optional(&self.pool)
                .await?
                .ok_or_else(|| {
                    AppError::not_found("host_not_found", "the machine has no such host")
                })?;
        sqlx::query(
            "INSERT INTO machine_host_settings (machine_id, name, enabled, updated_at)
             VALUES ($1, $2, $3, now())
             ON CONFLICT (machine_id, name) DO UPDATE
             SET enabled = EXCLUDED.enabled, updated_at = now()",
        )
        .bind(machine_id)
        .bind(&name)
        .bind(enabled)
        .execute(&self.pool)
        .await?;
        sqlx::query_as::<_, HostRow>(&format!("SELECT {HOST_COLUMNS} WHERE h.id = $1"))
            .bind(host_id)
            .fetch_optional(&self.pool)
            .await?
            .ok_or_else(|| AppError::not_found("host_not_found", "the machine has no such host"))
    }

    /// Whether a machine's main host is switched on. A machine with no hosts
    /// listed yet has nothing switched off.
    pub async fn machine_enabled(&self, machine_id: Uuid) -> Result<bool> {
        let enabled: Option<bool> = sqlx::query_scalar(
            "SELECT COALESCE(s.enabled, TRUE)
             FROM machine_hosts h
             LEFT JOIN machine_host_settings s
               ON s.machine_id = h.machine_id AND s.name = h.name
             WHERE h.machine_id = $1
             ORDER BY (h.kind = 'host') DESC, h.ordinal ASC, h.created_at ASC, h.id ASC
             LIMIT 1",
        )
        .bind(machine_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(enabled.unwrap_or(true))
    }

    /// Creates a pairing with a fresh single-use short code.
    ///
    /// Returns the row and the plaintext code; only its hash is stored. Forty
    /// random bits among a handful of live pairings makes a collision a
    /// unique-index violation, so a new code is drawn.
    pub async fn create_pairing(
        &self,
        machine_id: Uuid,
        created_by_device_id: Uuid,
        secret_hash: &str,
        scopes: &[PairScope],
        ttl: std::time::Duration,
    ) -> Result<(PairingRow, String)> {
        let expires_at =
            Utc::now() + Duration::from_std(ttl).unwrap_or_else(|_| Duration::seconds(300));
        let scopes = scope_strings(&PairScope::normalize(scopes.iter().copied()));
        for _ in 0..5 {
            let code = generate_short_code();
            let inserted = sqlx::query_as::<_, PairingRow>(
                "INSERT INTO pairings (id, machine_id, created_by_device_id, secret_hash,
                 code_hash, scopes, expires_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)
                 RETURNING id, machine_id, created_by_device_id, secret_hash, state, expires_at,
                 claimed_by_device_id, claimed_at, attempts, created_at, scopes",
            )
            .bind(Uuid::now_v7())
            .bind(machine_id)
            .bind(created_by_device_id)
            .bind(secret_hash)
            .bind(hash_pairing_code(&code))
            .bind(&scopes)
            .bind(expires_at)
            .fetch_one(&self.pool)
            .await;
            match inserted {
                Ok(row) => return Ok((row, code)),
                Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(AppError::internal(
            "could not allocate a unique pairing code",
        ))
    }

    /// Claims a pairing by machine and secret.
    ///
    /// Returns `(pairing, machine)`. Failed attempts are counted and burn every
    /// pending pairing for the machine once the limit is reached.
    pub async fn claim_pairing(
        &self,
        machine_id: Uuid,
        user_id: Uuid,
        device_id: Uuid,
        secret: &str,
        max_attempts: i32,
    ) -> Result<(PairingRow, MachineRow)> {
        let mut tx = self.pool.begin().await?;
        let candidates = sqlx::query_as::<_, PairingRow>(
            "SELECT id, machine_id, created_by_device_id, secret_hash, state, expires_at,
             claimed_by_device_id, claimed_at, attempts, created_at, scopes
             FROM pairings WHERE machine_id = $1 AND state = 'pending' AND expires_at > now()
             ORDER BY created_at DESC FOR UPDATE",
        )
        .bind(machine_id)
        .fetch_all(&mut *tx)
        .await?;

        let matched = candidates
            .iter()
            .find(|pairing| verify_pairing_secret(secret, &pairing.secret_hash));
        let Some(matched) = matched else {
            if candidates.is_empty() {
                tx.rollback().await.ok();
                return Err(AppError::bad_request_hint(
                    "pairing_invalid",
                    "pairing code is invalid or expired",
                    "Generate a new pairing on the daemon.",
                ));
            }
            sqlx::query(
                "UPDATE pairings SET attempts = attempts + 1,
                 state = CASE WHEN attempts + 1 >= $2 THEN 'revoked' ELSE state END
                 WHERE machine_id = $1 AND state = 'pending' AND expires_at > now()",
            )
            .bind(machine_id)
            .bind(max_attempts.max(1))
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Err(AppError::bad_request_hint(
                "pairing_invalid",
                "pairing code is invalid or expired",
                "Generate a new pairing on the daemon.",
            ));
        };
        if matched.attempts >= max_attempts.max(1) {
            tx.rollback().await.ok();
            return Err(AppError::bad_request_hint(
                "pairing_burned",
                "too many failed pairing attempts",
                "Generate a new pairing on the daemon.",
            ));
        }

        let out = Self::finish_claim(&mut tx, matched, user_id, device_id).await?;
        tx.commit().await?;
        Ok(out)
    }

    /// Claims a pairing by its typed short code.
    ///
    /// The code identifies the pairing, so there is no machine to burn on a
    /// wrong guess; the caller's per-user and per-IP rate limits are the
    /// brake. Another user's pairing answers exactly like an unknown code.
    pub async fn claim_pairing_by_code(
        &self,
        user_id: Uuid,
        device_id: Uuid,
        code_hash: &str,
    ) -> Result<(PairingRow, MachineRow)> {
        let invalid = || {
            AppError::bad_request_hint(
                "pairing_invalid",
                "pairing code is invalid or expired",
                "Check the code on the daemon, or generate a new one.",
            )
        };
        let mut tx = self.pool.begin().await?;
        let matched = sqlx::query_as::<_, PairingRow>(
            "SELECT p.id, p.machine_id, p.created_by_device_id, p.secret_hash, p.state,
             p.expires_at, p.claimed_by_device_id, p.claimed_at, p.attempts, p.created_at, p.scopes
             FROM pairings p JOIN machines m ON m.id = p.machine_id
             WHERE p.code_hash = $1 AND p.state = 'pending' AND p.expires_at > now()
             AND m.user_id = $2 FOR UPDATE OF p",
        )
        .bind(code_hash)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(invalid)?;
        let out = Self::finish_claim(&mut tx, &matched, user_id, device_id).await?;
        tx.commit().await?;
        Ok(out)
    }

    /// Marks `matched` claimed and links the device with the pairing's scopes.
    async fn finish_claim(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        matched: &PairingRow,
        user_id: Uuid,
        device_id: Uuid,
    ) -> Result<(PairingRow, MachineRow)> {
        let machine_id = matched.machine_id;
        // The claimant must own the machine.
        let machine = sqlx::query_as::<_, MachineRow>(
            "SELECT id, user_id, name, daemon_device_id, created_at, updated_at
             FROM machines WHERE id = $1 AND user_id = $2 FOR UPDATE",
        )
        .bind(machine_id)
        .bind(user_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| {
            AppError::forbidden("machine_forbidden", "machine belongs to another user")
        })?;

        let claimed = sqlx::query_as::<_, PairingRow>(
            "UPDATE pairings SET state = 'claimed', claimed_by_device_id = $2, claimed_at = now()
             WHERE id = $1 AND state = 'pending' AND expires_at > now()
             RETURNING id, machine_id, created_by_device_id, secret_hash, state, expires_at,
             claimed_by_device_id, claimed_at, attempts, created_at, scopes",
        )
        .bind(matched.id)
        .bind(device_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(|| AppError::conflict("pairing_used", "pairing was already claimed"))?;

        // Re-pairing replaces the scopes: the newest pairing is what the owner
        // chose last. A pairing over an account link (ADR-097) takes the link
        // over, so the owner's explicit choice is what the device holds.
        sqlx::query(
            "INSERT INTO machine_devices (machine_id, device_id, scopes, origin)
             VALUES ($1, $2, $3, 'pairing')
             ON CONFLICT (machine_id, device_id) DO UPDATE SET scopes = EXCLUDED.scopes,
             origin = 'pairing', paired_at = now()",
        )
        .bind(machine_id)
        .bind(device_id)
        .bind(&claimed.scopes)
        .execute(&mut **tx)
        .await?;
        Ok((claimed, machine))
    }

    /// Lists a user's pairings.
    pub async fn pairings(&self, user_id: Uuid) -> Result<Vec<PairingRow>> {
        Ok(sqlx::query_as::<_, PairingRow>(
            "SELECT p.id, p.machine_id, p.created_by_device_id, p.secret_hash, p.state,
             p.expires_at, p.claimed_by_device_id, p.claimed_at, p.attempts, p.created_at, p.scopes
             FROM pairings p JOIN machines m ON m.id = p.machine_id
             WHERE m.user_id = $1 ORDER BY p.created_at DESC LIMIT 100",
        )
        .bind(user_id)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Creates a login flow.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_auth_flow(
        &self,
        provider_id: &str,
        state: &str,
        nonce: &str,
        pkce_verifier: &str,
        redirect_uri: &str,
        new_device: &NewDevice,
        ttl: std::time::Duration,
    ) -> Result<AuthFlowRow> {
        let expires_at =
            Utc::now() + Duration::from_std(ttl).unwrap_or_else(|_| Duration::seconds(600));
        Ok(sqlx::query_as::<_, AuthFlowRow>(
            "INSERT INTO auth_flows
             (id, provider_id, state, nonce, pkce_verifier, redirect_uri, device_kind,
              device_name, proof_public_key, noise_static_public_key, platform, machine_name,
              expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
             RETURNING id, provider_id, state, nonce, pkce_verifier, redirect_uri, device_kind,
             device_name, proof_public_key, noise_static_public_key, platform, machine_name,
             expires_at",
        )
        .bind(Uuid::now_v7())
        .bind(provider_id)
        .bind(state)
        .bind(nonce)
        .bind(pkce_verifier)
        .bind(redirect_uri)
        .bind(new_device.kind.as_str())
        .bind(&new_device.name)
        .bind(&new_device.proof_public_key)
        .bind(&new_device.noise_static_public_key)
        .bind(&new_device.platform)
        .bind(&new_device.machine_name)
        .bind(expires_at)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Consumes a login flow atomically.
    pub async fn consume_auth_flow(&self, provider_id: &str, state: &str) -> Result<AuthFlowRow> {
        sqlx::query_as::<_, AuthFlowRow>(
            "UPDATE auth_flows SET consumed_at = now()
             WHERE state = $1 AND provider_id = $2 AND consumed_at IS NULL AND expires_at > now()
             RETURNING id, provider_id, state, nonce, pkce_verifier, redirect_uri, device_kind,
             device_name, proof_public_key, noise_static_public_key, platform, machine_name,
             expires_at",
        )
        .bind(state)
        .bind(provider_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| {
            AppError::bad_request_hint(
                "auth_flow_invalid",
                "login flow is invalid or expired",
                "Start the login again.",
            )
        })
    }

    /// Stores a device grant.
    pub async fn create_device_grant(&self, input: NewDeviceGrant<'_>) -> Result<DeviceGrantRow> {
        Ok(sqlx::query_as::<_, DeviceGrantRow>(
            "INSERT INTO device_authorizations
             (id, provider_id, device_code, user_code, verification_uri,
              verification_uri_complete, interval_secs, expires_at, device_kind, device_name,
              proof_public_key, noise_static_public_key, platform, machine_name)
             VALUES ($1,$2,$3,$4,$5,$6,$7, now() + make_interval(secs => $8), $9,$10,$11,$12,$13,$14)
             RETURNING id, provider_id, device_code, user_code, verification_uri,
             verification_uri_complete, interval_secs, expires_at, status, device_kind,
             device_name, proof_public_key, noise_static_public_key, platform, machine_name,
             user_id, device_id, session_id, refresh_ciphertext, last_polled_at",
        )
        .bind(Uuid::now_v7())
        .bind(input.provider_id)
        .bind(input.device_code)
        .bind(input.user_code)
        .bind(input.verification_uri)
        .bind(input.verification_uri_complete)
        .bind(input.interval_secs.max(1))
        .bind(input.expires_in.max(1) as f64)
        .bind(input.device.kind.as_str())
        .bind(&input.device.name)
        .bind(&input.device.proof_public_key)
        .bind(&input.device.noise_static_public_key)
        .bind(&input.device.platform)
        .bind(&input.device.machine_name)
        .fetch_one(&self.pool)
        .await?)
    }

    /// Loads a device grant.
    pub async fn device_grant(&self, grant_id: Uuid) -> Result<DeviceGrantRow> {
        sqlx::query_as::<_, DeviceGrantRow>(
            "SELECT id, provider_id, device_code, user_code, verification_uri,
             verification_uri_complete, interval_secs, expires_at, status, device_kind,
             device_name, proof_public_key, noise_static_public_key, platform, machine_name,
             user_id, device_id, session_id, refresh_ciphertext, last_polled_at
             FROM device_authorizations WHERE id = $1",
        )
        .bind(grant_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| AppError::not_found("grant_not_found", "device grant does not exist"))
    }

    /// Records a poll time and returns the grant.
    pub async fn note_device_poll(&self, grant_id: Uuid) -> Result<DeviceGrantRow> {
        sqlx::query_as::<_, DeviceGrantRow>(
            "UPDATE device_authorizations SET last_polled_at = now(), updated_at = now()
             WHERE id = $1
             RETURNING id, provider_id, device_code, user_code, verification_uri,
             verification_uri_complete, interval_secs, expires_at, status, device_kind,
             device_name, proof_public_key, noise_static_public_key, platform, machine_name,
             user_id, device_id, session_id, refresh_ciphertext, last_polled_at",
        )
        .bind(grant_id)
        .fetch_one(&self.pool)
        .await
        .map_err(Into::into)
    }

    /// Ends a still-pending device grant as `denied` or `expired`. Returns
    /// `false`, changing nothing, when the grant was no longer pending: a
    /// signed-in desktop may have approved it meanwhile (ADR-096), and a
    /// provider answer must never overwrite that approval.
    pub async fn end_pending_device_grant(&self, grant_id: Uuid, status: &str) -> Result<bool> {
        let updated = sqlx::query(
            "UPDATE device_authorizations SET status = $2, updated_at = now()
             WHERE id = $1 AND status = 'pending'",
        )
        .bind(grant_id)
        .bind(status)
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() == 1)
    }

    /// Marks a pending device grant approved and records the issued session,
    /// so a repeated poll can reissue an access token instead of a second
    /// session. Returns `false`, changing nothing, when the grant was no
    /// longer pending.
    pub async fn approve_device_grant(
        &self,
        grant_id: Uuid,
        user_id: Uuid,
        device_id: Uuid,
        session_id: Uuid,
        refresh_ciphertext: &[u8],
    ) -> Result<bool> {
        // Only a pending grant is approved: a desktop's approval (ADR-096)
        // may have landed while the provider's was being exchanged, and the
        // grant keeps the first.
        let updated = sqlx::query(
            "UPDATE device_authorizations SET status = 'approved', user_id = $2,
             device_id = $3, session_id = $4, refresh_ciphertext = $5, updated_at = now()
             WHERE id = $1 AND status = 'pending'",
        )
        .bind(grant_id)
        .bind(user_id)
        .bind(device_id)
        .bind(session_id)
        .bind(refresh_ciphertext)
        .execute(&self.pool)
        .await?;
        Ok(updated.rows_affected() == 1)
    }

    /// Loads a session row by id.
    pub async fn session(&self, id: Uuid) -> Result<SessionRow> {
        sqlx::query_as::<_, SessionRow>(
            "SELECT id, family_id, user_id, device_id, refresh_hash, access_jti, issued_at,
             expires_at, rotated_at, replaced_by, successor_secret, revoked_at, revoke_reason
             FROM sessions WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| AppError::not_found("session_not_found", "session does not exist"))
    }

    /// Revokes a pending pairing the caller owns.
    pub async fn revoke_pairing(&self, user_id: Uuid, pairing_id: Uuid) -> Result<PairingRow> {
        sqlx::query_as::<_, PairingRow>(
            "UPDATE pairings SET state = 'revoked'
             WHERE id = $1 AND state = 'pending'
             AND machine_id IN (SELECT id FROM machines WHERE user_id = $2)
             RETURNING id, machine_id, created_by_device_id, secret_hash, state, expires_at,
             claimed_by_device_id, claimed_at, attempts, created_at, scopes",
        )
        .bind(pairing_id)
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| {
            AppError::not_found(
                "pairing_not_found",
                "pairing does not exist or is not pending",
            )
        })
    }

    /// Issues a brand-new session family.
    pub async fn issue_session(
        &self,
        keystore: &Keystore,
        config: &Config,
        user_id: Uuid,
        device_id: Uuid,
        user_agent: Option<&str>,
        ip: Option<&str>,
    ) -> Result<IssuedSession> {
        // The session and the account links it makes eligible commit together
        // under the account's link lock (ADR-097): a computer enrolling or
        // saying hello at the same moment either commits first and is seen
        // here, or waits and sees this session.
        let mut tx = self.pool.begin().await?;
        lock_account_links(&mut tx, user_id).await?;
        let (row, refresh) =
            insert_session(&mut *tx, config, user_id, device_id, user_agent, ip).await?;
        let relinked = reconcile_account_links_locked(&mut tx, user_id).await?;
        tx.commit().await?;
        self.relinked.mark(relinked);
        // A new session can move the expiry the daemons were told.
        self.relist_account_links_of(device_id).await;
        let access_token = issue_access_token(
            keystore,
            &user_id.to_string(),
            &device_id.to_string(),
            &row.id.to_string(),
            &row.family_id.to_string(),
            &row.access_jti.to_string(),
            &self.token_scopes(device_id).await?,
            config.session_ttl_secs,
        )?;
        Ok(IssuedSession {
            tokens: ConnectSessionTokens {
                access_token,
                refresh_token: refresh,
                expires_in: config.session_ttl_secs,
                token_type: "Bearer".to_string(),
            },
            session: row,
        })
    }

    /// Rotates a refresh token with process-wide single-flight semantics.
    ///
    /// A transaction-scoped advisory lock serialises rotations in one family,
    /// and a short idempotent window returns the same successor for a retry
    /// (ADR-011 quirk 11). Outside the window, reuse revokes the family.
    pub async fn rotate_session(
        &self,
        keystore: &Keystore,
        config: &Config,
        envelope: &Envelope,
        refresh_token: &str,
        user_agent: Option<&str>,
        ip: Option<&str>,
    ) -> Result<IssuedSession> {
        let hash = hash_refresh_token(refresh_token);
        let family_id: Option<Uuid> =
            sqlx::query_scalar("SELECT family_id FROM sessions WHERE refresh_hash = $1")
                .bind(&hash)
                .fetch_optional(&self.pool)
                .await?;
        let Some(family_id) = family_id else {
            return Err(AppError::unauthorized(
                "invalid_grant",
                "refresh token is invalid",
            ));
        };

        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1)::bigint)")
            .bind(family_id.to_string())
            .execute(&mut *tx)
            .await?;

        let current = sqlx::query_as::<_, SessionRow>(
            "SELECT id, family_id, user_id, device_id, refresh_hash, access_jti, issued_at,
             expires_at, rotated_at, replaced_by, successor_secret, revoked_at, revoke_reason
             FROM sessions WHERE refresh_hash = $1 FOR UPDATE",
        )
        .bind(&hash)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| AppError::unauthorized("invalid_grant", "refresh token is invalid"))?;

        // Checked first: whatever else is wrong with this token, a revoked
        // device must be told so, or its client keeps the dead key.
        if device_revoked_in(&mut *tx, current.device_id).await? {
            tx.rollback().await.ok();
            return Err(revoked_device_session_error());
        }
        if current.revoked_at.is_some() || current.expires_at <= Utc::now() {
            tx.rollback().await.ok();
            return Err(AppError::unauthorized(
                "invalid_grant",
                "refresh token was revoked or expired",
            ));
        }

        match classify_reuse(
            current.rotated_at,
            Utc::now(),
            Duration::seconds(config.refresh_grace_secs),
        ) {
            ReuseDecision::ReplaySuccessor => {
                let successor_id = current.replaced_by.ok_or_else(|| {
                    AppError::unauthorized("invalid_grant", "no successor session")
                })?;
                let successor = sqlx::query_as::<_, SessionRow>(
                    "SELECT id, family_id, user_id, device_id, refresh_hash, access_jti, issued_at,
                     expires_at, rotated_at, replaced_by, successor_secret, revoked_at, revoke_reason
                     FROM sessions WHERE id = $1",
                )
                .bind(successor_id)
                .fetch_one(&mut *tx)
                .await?;
                if successor.revoked_at.is_some() || successor.rotated_at.is_some() {
                    tx.rollback().await.ok();
                    return Err(AppError::unauthorized(
                        "invalid_grant",
                        "refresh token was already rotated",
                    ));
                }
                let sealed: SealedSecret = current
                    .successor_secret
                    .as_deref()
                    .and_then(|bytes| serde_json::from_slice(bytes).ok())
                    .ok_or_else(|| {
                        AppError::unauthorized("invalid_grant", "successor token is unavailable")
                    })?;
                let aad = format!("successor:{}", current.id);
                let successor_refresh = envelope.open_str(&sealed, aad.as_bytes())?;
                // Read scopes on the transaction's own connection (never
                // `&self.pool` while holding `tx`, which can deadlock the pool
                // under concurrent refreshes) and sign after commit.
                let scopes = token_scopes_in(&mut *tx, successor.device_id).await?;
                tx.commit().await?;
                let access_token = issue_access_token(
                    keystore,
                    &successor.user_id.to_string(),
                    &successor.device_id.to_string(),
                    &successor.id.to_string(),
                    &successor.family_id.to_string(),
                    &successor.access_jti.to_string(),
                    &scopes,
                    config.session_ttl_secs,
                )?;
                return Ok(IssuedSession {
                    tokens: ConnectSessionTokens {
                        access_token,
                        refresh_token: successor_refresh,
                        expires_in: config.session_ttl_secs,
                        token_type: "Bearer".to_string(),
                    },
                    session: successor,
                });
            }
            ReuseDecision::RevokeFamily => {
                sqlx::query(
                    "UPDATE sessions SET revoked_at = now(), revoke_reason = 'refresh_reuse'
                     WHERE family_id = $1 AND revoked_at IS NULL",
                )
                .bind(current.family_id)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                // Every relay socket opened under the family closes now: a
                // copied token's socket must not outlive it (ADR-218).
                self.revoked_families.mark(current.family_id);
                // Routine refreshes are not audited (ADR-127); a replayed
                // token that revoked a family is.
                self.audit(
                    Some(current.user_id),
                    Some(current.device_id),
                    "auth.refresh_reused",
                    Some("session"),
                    Some(&current.family_id.to_string()),
                    serde_json::json!({}),
                )
                .await
                .ok();
                // The family may have been the device's last live session:
                // its account links go, and their daemons are told. If
                // another session keeps them, their expiry may move.
                self.reconcile_account_links(current.user_id).await?;
                self.relist_account_links_of(current.device_id).await;
                return Err(AppError::unauthorized(
                    "refresh_reused",
                    "refresh token reuse revoked the session family",
                ));
            }
            ReuseDecision::Rotate => {}
        }

        let new_refresh = random_b64(32);
        let new_id = Uuid::now_v7();
        let new_jti = Uuid::now_v7();
        let expires_at = Utc::now() + config.refresh_ttl();
        let successor = sqlx::query_as::<_, SessionRow>(
            "INSERT INTO sessions (id, family_id, user_id, device_id, refresh_hash, access_jti,
             expires_at, user_agent, ip)
             VALUES ($1,$2,$3,$4,$5,$6, $7, $8, $9)
             RETURNING id, family_id, user_id, device_id, refresh_hash, access_jti, issued_at,
             expires_at, rotated_at, replaced_by, successor_secret, revoked_at, revoke_reason",
        )
        .bind(new_id)
        .bind(current.family_id)
        .bind(current.user_id)
        .bind(current.device_id)
        .bind(hash_refresh_token(&new_refresh))
        .bind(new_jti)
        .bind(expires_at)
        .bind(user_agent)
        .bind(ip)
        .fetch_one(&mut *tx)
        .await?;

        let aad = format!("successor:{}", current.id);
        let sealed = envelope.seal_str(&new_refresh, aad.as_bytes())?;
        let sealed =
            serde_json::to_vec(&sealed).map_err(|_| AppError::internal("seal successor"))?;
        sqlx::query(
            "UPDATE sessions SET rotated_at = now(), replaced_by = $2, successor_secret = $3
             WHERE id = $1",
        )
        .bind(current.id)
        .bind(new_id)
        .bind(sealed)
        .execute(&mut *tx)
        .await?;

        let scopes = token_scopes_in(&mut *tx, successor.device_id).await?;
        tx.commit().await?;
        let access_token = issue_access_token(
            keystore,
            &successor.user_id.to_string(),
            &successor.device_id.to_string(),
            &successor.id.to_string(),
            &successor.family_id.to_string(),
            &successor.access_jti.to_string(),
            &scopes,
            config.session_ttl_secs,
        )?;
        // The rotated session lasts longer: the daemons this device reaches
        // through its account are told the later expiry.
        self.relist_account_links_of(successor.device_id).await;
        Ok(IssuedSession {
            tokens: ConnectSessionTokens {
                access_token,
                refresh_token: new_refresh,
                expires_in: config.session_ttl_secs,
                token_type: "Bearer".to_string(),
            },
            session: successor,
        })
    }

    /// Revokes a whole family. When it was the device's last live session,
    /// the device's account links go and their daemons are told (ADR-097);
    /// pairing links stay.
    pub async fn revoke_family(&self, family_id: Uuid, reason: &str) -> Result<()> {
        let revoked: Vec<(Uuid, Uuid)> = sqlx::query_as(
            "UPDATE sessions SET revoked_at = now(), revoke_reason = $2
             WHERE family_id = $1 AND revoked_at IS NULL
             RETURNING user_id, device_id",
        )
        .bind(family_id)
        .bind(reason)
        .fetch_all(&self.pool)
        .await?;
        // Its relay sockets close too (ADR-218), even when an earlier call
        // already revoked every row.
        self.revoked_families.mark(family_id);
        if let Some((user_id, device_id)) = revoked.first() {
            self.reconcile_account_links(*user_id).await?;
            // Another session may keep the links, with an earlier expiry.
            self.relist_account_links_of(*device_id).await;
        }
        Ok(())
    }

    /// Loads and validates the session behind an access token.
    pub async fn authenticate(&self, claims: &AccessClaims) -> Result<Authenticated> {
        #[derive(FromRow)]
        struct AuthRow {
            s_id: Uuid,
            s_family_id: Uuid,
            s_user_id: Uuid,
            s_device_id: Uuid,
            s_refresh_hash: String,
            s_access_jti: Uuid,
            s_issued_at: DateTime<Utc>,
            s_expires_at: DateTime<Utc>,
            s_rotated_at: Option<DateTime<Utc>>,
            s_replaced_by: Option<Uuid>,
            s_successor_secret: Option<Vec<u8>>,
            s_revoked_at: Option<DateTime<Utc>>,
            s_revoke_reason: Option<String>,
            d_id: Uuid,
            d_user_id: Uuid,
            d_machine_id: Option<Uuid>,
            d_kind: String,
            d_name: String,
            d_proof_public_key: Vec<u8>,
            d_noise_static_public_key: Option<Vec<u8>>,
            d_platform: Option<String>,
            d_last_seen: Option<DateTime<Utc>>,
            d_revoked_at: Option<DateTime<Utc>>,
            d_created_at: DateTime<Utc>,
            u_id: Uuid,
            u_email: Option<String>,
            u_display_name: Option<String>,
            u_avatar_url: Option<String>,
            u_created_at: DateTime<Utc>,
            u_require_device_approval: bool,
            u_library_sync: bool,
            u_library_sync_revision: i64,
            a_code: Option<String>,
            a_expires_at: Option<DateTime<Utc>>,
        }

        let session_id = Uuid::parse_str(&claims.session_id)
            .map_err(|_| AppError::unauthorized("invalid_token", "bad session id"))?;
        let device_id = Uuid::parse_str(&claims.device_id)
            .map_err(|_| AppError::unauthorized("invalid_token", "bad device id"))?;
        let user_id = Uuid::parse_str(&claims.sub)
            .map_err(|_| AppError::unauthorized("invalid_token", "bad user id"))?;
        let row = sqlx::query_as::<_, AuthRow>(
            "SELECT
                 s.id AS s_id,
                 s.family_id AS s_family_id,
                 s.user_id AS s_user_id,
                 s.device_id AS s_device_id,
                 s.refresh_hash AS s_refresh_hash,
                 s.access_jti AS s_access_jti,
                 s.issued_at AS s_issued_at,
                 s.expires_at AS s_expires_at,
                 s.rotated_at AS s_rotated_at,
                 s.replaced_by AS s_replaced_by,
                 s.successor_secret AS s_successor_secret,
                 s.revoked_at AS s_revoked_at,
                 s.revoke_reason AS s_revoke_reason,
                 d.id AS d_id,
                 d.user_id AS d_user_id,
                 d.machine_id AS d_machine_id,
                 d.kind AS d_kind,
                 d.name AS d_name,
                 d.proof_public_key AS d_proof_public_key,
                 d.noise_static_public_key AS d_noise_static_public_key,
                 d.platform AS d_platform,
                 d.last_seen AS d_last_seen,
                 d.revoked_at AS d_revoked_at,
                 d.created_at AS d_created_at,
                 u.id AS u_id,
                 u.email AS u_email,
                 u.display_name AS u_display_name,
                 u.avatar_url AS u_avatar_url,
                 u.created_at AS u_created_at,
                 u.require_device_approval AS u_require_device_approval,
                 u.library_sync AS u_library_sync,
                 u.library_sync_revision AS u_library_sync_revision,
                 a.code AS a_code,
                 a.expires_at AS a_expires_at
             FROM sessions s
             JOIN devices d ON d.id = s.device_id
             JOIN users u ON u.id = s.user_id
             LEFT JOIN device_approvals a ON a.device_id = d.id
             WHERE s.id = $1",
        )
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await?
        .ok_or_else(|| AppError::unauthorized("invalid_token", "session no longer exists"))?;

        let session = SessionRow {
            id: row.s_id,
            family_id: row.s_family_id,
            user_id: row.s_user_id,
            device_id: row.s_device_id,
            refresh_hash: row.s_refresh_hash,
            access_jti: row.s_access_jti,
            issued_at: row.s_issued_at,
            expires_at: row.s_expires_at,
            rotated_at: row.s_rotated_at,
            replaced_by: row.s_replaced_by,
            successor_secret: row.s_successor_secret,
            revoked_at: row.s_revoked_at,
            revoke_reason: row.s_revoke_reason,
        };
        let device = DeviceRow {
            id: row.d_id,
            user_id: row.d_user_id,
            machine_id: row.d_machine_id,
            kind: row.d_kind,
            name: row.d_name,
            proof_public_key: row.d_proof_public_key,
            noise_static_public_key: row.d_noise_static_public_key,
            platform: row.d_platform,
            last_seen: row.d_last_seen,
            revoked_at: row.d_revoked_at,
            created_at: row.d_created_at,
            host_machine_id: None,
        };
        if session.revoked_at.is_some() {
            if device.revoked_at.is_some() {
                return Err(revoked_device_session_error());
            }
            return Err(AppError::unauthorized(
                "session_revoked",
                "session was revoked",
            ));
        }
        if session.user_id != user_id
            || session.device_id != device_id
            || session.access_jti.to_string() != claims.jti
            || session.family_id.to_string() != claims.family_id
        {
            return Err(AppError::unauthorized(
                "invalid_token",
                "access token does not match its session",
            ));
        }
        if device.revoked_at.is_some() {
            return Err(revoked_device_session_error());
        }
        let approval = row
            .a_code
            .zip(row.a_expires_at)
            .map(|(code, expires_at)| PendingApproval {
                device_id: device.id,
                code,
                expires_at,
            });
        if let Some(waiting) = &approval
            && waiting.expires_at <= Utc::now()
        {
            // Nobody approved it in time: it is removed, as a person
            // removing it would (ADR-121).
            self.revoke_device(user_id, device_id).await?;
            return Err(revoked_device_session_error());
        }
        let user = UserRow {
            id: row.u_id,
            email: row.u_email,
            display_name: row.u_display_name,
            avatar_url: row.u_avatar_url,
            created_at: row.u_created_at,
            require_device_approval: row.u_require_device_approval,
            library_sync: row.u_library_sync,
            library_sync_revision: row.u_library_sync_revision,
        };
        Ok(Authenticated {
            user,
            device,
            session,
            approval,
        })
    }

    /// Records presence.
    ///
    /// `last_seen_at` is when the relay last heard from the device: the
    /// connect time for an online write, and the last inbound frame (not the
    /// moment the relay noticed the silence) for an offline one (ADR-089).
    pub async fn set_presence(
        &self,
        device_id: Uuid,
        user_id: Uuid,
        machine_id: Option<Uuid>,
        online: bool,
        last_seen_at: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO presence (device_id, user_id, machine_id, status, last_seen_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, now())
             ON CONFLICT (device_id) DO UPDATE SET status = $4, machine_id = $3,
             last_seen_at = $5, updated_at = now()",
        )
        .bind(device_id)
        .bind(user_id)
        .bind(machine_id)
        .bind(if online { "online" } else { "offline" })
        .bind(last_seen_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Moves an online device's `last_seen_at` forward.
    ///
    /// The relay calls this about once a minute for each connected daemon, so
    /// a relay that crashes without writing "offline" still leaves a
    /// last-seen time no older than that.
    pub async fn touch_presence(&self, device_id: Uuid, last_seen_at: DateTime<Utc>) -> Result<()> {
        self.touch_presence_batch(&[(device_id, last_seen_at)])
            .await?;
        Ok(())
    }

    /// Each device occurs at most once, coalesced by the relay. An offline
    /// write or a newer connection can overtake a batch in flight.
    pub(crate) async fn touch_presence_batch(
        &self,
        batch: &[(Uuid, DateTime<Utc>)],
    ) -> Result<u64> {
        let (devices, times): (Vec<_>, Vec<_>) = batch.iter().copied().unzip();
        Ok(sqlx::query(
            "UPDATE presence p SET last_seen_at = beat.seen, updated_at = now()
             FROM unnest($1::uuid[], $2::timestamptz[]) AS beat(device, seen)
             WHERE p.device_id = beat.device AND p.status = 'online'
               AND p.last_seen_at < beat.seen",
        )
        .bind(devices)
        .bind(times)
        .execute(&self.pool)
        .await?
        .rows_affected())
    }

    /// When the relay last heard from a device, if it ever connected.
    pub async fn presence_last_seen(&self, device_id: Uuid) -> Result<Option<DateTime<Utc>>> {
        Ok(
            sqlx::query_scalar("SELECT last_seen_at FROM presence WHERE device_id = $1")
                .bind(device_id)
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    /// Appends an audit entry. Metadata must never contain payloads or secrets.
    pub async fn audit(
        &self,
        user_id: Option<Uuid>,
        actor_device_id: Option<Uuid>,
        action: &str,
        target_type: Option<&str>,
        target_id: Option<&str>,
        metadata: serde_json::Value,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO audit_log (user_id, actor_device_id, action, target_type, target_id, metadata)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(user_id)
        .bind(actor_device_id)
        .bind(action)
        .bind(target_type)
        .bind(target_id)
        .bind(metadata)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Pages the audit log newest first.
    pub async fn audit_page(
        &self,
        user_id: Uuid,
        before_id: Option<i64>,
        limit: i64,
    ) -> Result<Vec<AuditRow>> {
        let limit = limit.clamp(1, 200);
        Ok(sqlx::query_as::<_, AuditRow>(
            "SELECT id, actor_device_id, action, target_type, target_id, metadata, at
             FROM audit_log
             WHERE user_id = $1 AND ($2::bigint IS NULL OR id < $2)
             ORDER BY id DESC LIMIT $3",
        )
        .bind(user_id)
        .bind(before_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?)
    }

    /// Stores an envelope-encrypted secret, replacing any value with the same
    /// `(purpose, name)`.
    pub async fn put_secret(
        &self,
        user_id: Uuid,
        purpose: &str,
        name: &str,
        plaintext: &str,
        envelope: &Envelope,
    ) -> Result<()> {
        let aad = format!("{purpose}\0{name}");
        let sealed = envelope.seal_str(plaintext, aad.as_bytes())?;
        sqlx::query(
            "INSERT INTO encrypted_secrets
             (id, user_id, name, purpose, dek_nonce, wrapped_dek, nonce, ciphertext)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8)
             ON CONFLICT (user_id, purpose, name) DO UPDATE SET
             dek_nonce = $5, wrapped_dek = $6, nonce = $7, ciphertext = $8, updated_at = now()",
        )
        .bind(Uuid::now_v7())
        .bind(user_id)
        .bind(name)
        .bind(purpose)
        .bind(&sealed.dek_nonce)
        .bind(&sealed.wrapped_dek)
        .bind(&sealed.nonce)
        .bind(&sealed.ciphertext)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Reads an envelope-encrypted secret.
    pub async fn get_secret(
        &self,
        user_id: Uuid,
        purpose: &str,
        name: &str,
        envelope: &Envelope,
    ) -> Result<Option<String>> {
        let row: Option<SecretColumns> = sqlx::query_as(
            "SELECT dek_nonce, wrapped_dek, nonce, ciphertext FROM encrypted_secrets
             WHERE user_id = $1 AND purpose = $2 AND name = $3",
        )
        .bind(user_id)
        .bind(purpose)
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        let Some((dek_nonce, wrapped_dek, nonce, ciphertext)) = row else {
            return Ok(None);
        };
        let sealed = SealedSecret {
            dek_nonce,
            wrapped_dek,
            nonce,
            ciphertext,
        };
        let aad = format!("{purpose}\0{name}");
        Ok(Some(envelope.open_str(&sealed, aad.as_bytes())?))
    }

    /// Deletes a secret.
    pub async fn delete_secret(&self, user_id: Uuid, purpose: &str, name: &str) -> Result<()> {
        sqlx::query(
            "DELETE FROM encrypted_secrets WHERE user_id = $1 AND purpose = $2 AND name = $3",
        )
        .bind(user_id)
        .bind(purpose)
        .bind(name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Appends a usage row (Phase 5 sync target).
    pub async fn insert_usage(
        &self,
        user_id: Uuid,
        machine_id: Option<Uuid>,
        event: &UsageEvent,
    ) -> Result<i64> {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO usage_events
             (user_id, machine_id, thread_id, run_id, harness, model, provider, tokens_in,
              tokens_out, tokens_cached, cost_micros, ttft_ms, tps, ts, raw)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15) RETURNING id",
        )
        .bind(user_id)
        .bind(machine_id)
        .bind(&event.thread_id)
        .bind(&event.run_id)
        .bind(&event.harness)
        .bind(&event.model)
        .bind(&event.provider)
        .bind(event.tokens_in)
        .bind(event.tokens_out)
        .bind(event.tokens_cached)
        .bind(event.cost_micros)
        .bind(event.ttft_ms)
        .bind(event.tps)
        .bind(event.ts)
        .bind(&event.raw)
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    /// Replaces one machine's account-limits snapshot (ADR-065) and drops
    /// the user's snapshots older than a day.
    pub async fn put_account_limits(
        &self,
        user_id: Uuid,
        machine_id: Uuid,
        report: &str,
    ) -> Result<()> {
        let mut transaction = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO account_limit_snapshots (user_id, machine_id, report, received_at)
             VALUES ($1, $2, $3, now())
             ON CONFLICT (user_id, machine_id)
             DO UPDATE SET report = EXCLUDED.report, received_at = EXCLUDED.received_at",
        )
        .bind(user_id)
        .bind(machine_id)
        .bind(report)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            "DELETE FROM account_limit_snapshots
             WHERE user_id = $1 AND received_at < now() - interval '24 hours'",
        )
        .bind(user_id)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(())
    }

    /// Every machine's account-limits snapshot received after `since`, as
    /// `(machine id, machine name, received at, report)`, oldest machine
    /// first.
    pub async fn account_limits(
        &self,
        user_id: Uuid,
        since: DateTime<Utc>,
    ) -> Result<Vec<(Uuid, String, DateTime<Utc>, String)>> {
        let rows = sqlx::query_as::<_, (Uuid, String, DateTime<Utc>, String)>(
            "SELECT snapshots.machine_id, machines.name, snapshots.received_at, snapshots.report
             FROM account_limit_snapshots snapshots
             JOIN machines ON machines.id = snapshots.machine_id
             WHERE snapshots.user_id = $1 AND machines.user_id = $1
               AND snapshots.received_at > $2
             ORDER BY machines.created_at ASC, machines.id ASC",
        )
        .bind(user_id)
        .bind(since)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    /// Stores a ledger batch idempotently by `(user_id, row_id)`.
    pub async fn sync_usage(
        &self,
        user_id: Uuid,
        machine_id: Option<Uuid>,
        rows: &[UsageSyncRow],
    ) -> Result<UsageSyncResponse> {
        if rows.is_empty() {
            return Ok(UsageSyncResponse::default());
        }
        // 30 bind parameters per row: 250 rows = 7,500 binds, well below
        // Postgres's 65,535 parameter ceiling.
        const USAGE_INSERT_CHUNK: usize = 250;
        let mut response = UsageSyncResponse::default();
        let mut transaction = self.pool.begin().await?;
        for chunk in rows.chunks(USAGE_INSERT_CHUNK) {
            let mut query = sqlx::QueryBuilder::<Postgres>::new(
                "INSERT INTO usage_events \
                 (user_id, machine_id, row_id, thread_id, run_id, workspace, machine, account, \
                  harness, model, provider, credential_id, source, correlation_id, tokens_in, \
                  tokens_out, tokens_cached, tokens_cached_creation, cost_micros, cost_source, \
                  price_table, ttft_ms, tps, generation_ms, wall_ms, started_at, completed_at, \
                  ts, raw, deduped, synced_at) ",
            );
            query.push_values(chunk, |mut b, row| {
                b.push_bind(user_id)
                    .push_bind(machine_id)
                    .push_bind(&row.row_id)
                    .push_bind(&row.thread_id)
                    .push_bind(&row.run_id)
                    .push_bind(&row.workspace)
                    .push_bind(&row.machine)
                    .push_bind(&row.account)
                    .push_bind(&row.harness)
                    .push_bind(&row.model)
                    .push_bind(&row.provider)
                    .push_bind(&row.credential)
                    .push_bind(provenance_label(row.source))
                    .push_bind(&row.correlation_id)
                    .push_bind(row.tokens_in as i64)
                    .push_bind(row.tokens_out as i64)
                    .push_bind(row.tokens_cached_read as i64)
                    .push_bind(row.tokens_cached_creation as i64)
                    .push_bind(row.cost_micros as i64)
                    .push_bind(cost_source_label(row.cost_source))
                    .push_bind(&row.price_table)
                    .push_bind(row.ttft_ms.map(|value| value as i64))
                    .push_bind(row.tps)
                    .push_bind(row.generation_ms as i64)
                    .push_bind(row.wall_ms as i64)
                    .push_bind(row.started_at)
                    .push_bind(row.completed_at)
                    .push_bind(row.ts)
                    .push_bind(&row.raw)
                    .push_bind(row.deduped)
                    .push("now()");
            });
            query.push(" ON CONFLICT DO NOTHING");
            let inserted = query
                .build()
                .execute(&mut *transaction)
                .await?
                .rows_affected();
            response.accepted += inserted;
            response.duplicates += (chunk.len() as u64).saturating_sub(inserted);
        }
        transaction.commit().await?;
        Ok(response)
    }

    /// Aggregates the account's synced ledger.
    #[allow(clippy::too_many_arguments)]
    pub async fn aggregate_usage(
        &self,
        user_id: Uuid,
        scope: UsageScope,
        scope_id: Option<&str>,
        since: Option<DateTime<Utc>>,
        until: Option<DateTime<Utc>>,
        group_by: UsageGroupBy,
        bucket: Option<UsageBucket>,
    ) -> Result<UsageReport> {
        let (thread, workspace, machine) = match scope {
            UsageScope::Thread => (scope_id, None, None),
            UsageScope::Workspace => (None, scope_id, None),
            UsageScope::Machine => (None, None, scope_id),
            UsageScope::Global => (None, None, None),
        };
        let filter = "FROM usage_events
             WHERE user_id = $1
               AND NOT deduped
               AND ($2::text IS NULL OR thread_id = $2)
               AND ($3::text IS NULL OR workspace = $3)
               AND ($4::text IS NULL OR machine = $4)
               AND ($5::timestamptz IS NULL OR ts >= $5)
               AND ($6::timestamptz IS NULL OR ts < $6)";
        let query = format!(
            "SELECT
                COALESCE(SUM(tokens_in), 0)::bigint AS input_tokens,
                COALESCE(SUM(tokens_out), 0)::bigint AS output_tokens,
                COALESCE(SUM(tokens_cached), 0)::bigint AS cached_input_tokens,
                COALESCE(SUM(tokens_cached_creation), 0)::bigint AS cached_creation_tokens,
                COALESCE(SUM(cost_micros), 0)::bigint AS cost_micros,
                COALESCE(AVG(ttft_ms) FILTER (WHERE ttft_ms IS NOT NULL), 0)::float8 AS ttft_ms,
                COALESCE(AVG(tps) FILTER (WHERE tps IS NOT NULL), 0)::float8 AS tps,
                COALESCE(SUM(wall_ms), 0)::bigint AS wall_ms,
                COALESCE(SUM(generation_ms), 0)::bigint AS generation_ms,
                COUNT(*)::bigint AS turns,
                MIN(COALESCE(started_at, ts)) AS first_at,
                MAX(COALESCE(completed_at, ts)) AS last_at
             {filter}"
        );
        let total = sqlx::query(&query)
            .bind(user_id)
            .bind(thread)
            .bind(workspace)
            .bind(machine)
            .bind(since)
            .bind(until)
            .fetch_one(&self.pool)
            .await?;
        let totals = totals_from_pg(&total);

        let mut groups = Vec::new();
        if let Some(expression) = group_expression(group_by) {
            let query = format!(
                "SELECT {expression} AS group_key,
                    COALESCE(SUM(tokens_in), 0)::bigint AS input_tokens,
                    COALESCE(SUM(tokens_out), 0)::bigint AS output_tokens,
                    COALESCE(SUM(tokens_cached), 0)::bigint AS cached_input_tokens,
                    COALESCE(SUM(tokens_cached_creation), 0)::bigint AS cached_creation_tokens,
                    COALESCE(SUM(cost_micros), 0)::bigint AS cost_micros,
                    COALESCE(AVG(ttft_ms) FILTER (WHERE ttft_ms IS NOT NULL), 0)::float8 AS ttft_ms,
                    COALESCE(AVG(tps) FILTER (WHERE tps IS NOT NULL), 0)::float8 AS tps,
                    COALESCE(SUM(wall_ms), 0)::bigint AS wall_ms,
                    COALESCE(SUM(generation_ms), 0)::bigint AS generation_ms,
                    COUNT(*)::bigint AS turns,
                    MIN(COALESCE(started_at, ts)) AS first_at,
                    MAX(COALESCE(completed_at, ts)) AS last_at
                 {filter}
                 GROUP BY group_key
                 ORDER BY group_key ASC"
            );
            let rows = sqlx::query(&query)
                .bind(user_id)
                .bind(thread)
                .bind(workspace)
                .bind(machine)
                .bind(since)
                .bind(until)
                .fetch_all(&self.pool)
                .await?;
            groups = rows
                .iter()
                .map(|row| UsageGroup {
                    key: row.try_get::<String, _>("group_key").unwrap_or_default(),
                    totals: totals_from_pg(row),
                })
                .collect();
        }

        let mut buckets = Vec::new();
        if let Some(width) = bucket {
            let unit = match width {
                UsageBucket::Hour => "hour",
                UsageBucket::Day => "day",
            };
            let query = format!(
                "SELECT date_trunc($7, COALESCE(ts, completed_at)) AS bucket_at,
                    COALESCE(SUM(tokens_in), 0)::bigint AS input_tokens,
                    COALESCE(SUM(tokens_out), 0)::bigint AS output_tokens,
                    COALESCE(SUM(tokens_cached), 0)::bigint AS cached_input_tokens,
                    COALESCE(SUM(tokens_cached_creation), 0)::bigint AS cached_creation_tokens,
                    COALESCE(SUM(cost_micros), 0)::bigint AS cost_micros,
                    COALESCE(AVG(ttft_ms) FILTER (WHERE ttft_ms IS NOT NULL), 0)::float8 AS ttft_ms,
                    COALESCE(AVG(tps) FILTER (WHERE tps IS NOT NULL), 0)::float8 AS tps,
                    COALESCE(SUM(wall_ms), 0)::bigint AS wall_ms,
                    COALESCE(SUM(generation_ms), 0)::bigint AS generation_ms,
                    COUNT(*)::bigint AS turns,
                    MIN(COALESCE(started_at, ts)) AS first_at,
                    MAX(COALESCE(completed_at, ts)) AS last_at
                 {filter}
                 GROUP BY bucket_at
                 ORDER BY bucket_at ASC"
            );
            let rows = sqlx::query(&query)
                .bind(user_id)
                .bind(thread)
                .bind(workspace)
                .bind(machine)
                .bind(since)
                .bind(until)
                .bind(unit)
                .fetch_all(&self.pool)
                .await?;
            buckets = rows
                .iter()
                .filter_map(|row| {
                    let start: DateTime<Utc> = row.try_get("bucket_at").ok()?;
                    let end = match width {
                        UsageBucket::Hour => start + Duration::hours(1),
                        UsageBucket::Day => start + Duration::days(1),
                    };
                    Some(UsageBucketPoint {
                        start,
                        end,
                        totals: totals_from_pg(row),
                    })
                })
                .collect();
        }

        Ok(UsageReport {
            scope,
            scope_id: scope_id.map(str::to_owned),
            range: rein_protocol::UsageRange { since, until },
            group_by,
            bucket,
            series_group_by: None,
            totals,
            buckets,
            series: Vec::new(),
            groups,
            merged: std::collections::BTreeMap::new(),
        })
    }
}

fn group_expression(group_by: UsageGroupBy) -> Option<&'static str> {
    match group_by {
        UsageGroupBy::None => None,
        UsageGroupBy::Thread => Some("COALESCE(thread_id, 'unscoped')"),
        UsageGroupBy::Workspace => Some("COALESCE(workspace, 'unscoped')"),
        UsageGroupBy::Machine => Some("COALESCE(machine, 'unscoped')"),
        UsageGroupBy::Harness => Some("COALESCE(harness, 'unknown')"),
        UsageGroupBy::Model => Some("COALESCE(model, 'unknown')"),
    }
}

fn totals_from_pg(row: &sqlx::postgres::PgRow) -> UsageTotals {
    let wall_ms = row.try_get::<i64, _>("wall_ms").unwrap_or(0).max(0) as u64;
    let first_at = row
        .try_get::<Option<DateTime<Utc>>, _>("first_at")
        .ok()
        .flatten();
    let last_at = row
        .try_get::<Option<DateTime<Utc>>, _>("last_at")
        .ok()
        .flatten();
    let runtime_ms = match (first_at, last_at) {
        (Some(first), Some(last)) => (last - first).num_milliseconds().max(0) as u64,
        _ => wall_ms,
    };
    UsageTotals {
        input_tokens: row.try_get::<i64, _>("input_tokens").unwrap_or(0).max(0) as u64,
        output_tokens: row.try_get::<i64, _>("output_tokens").unwrap_or(0).max(0) as u64,
        cached_input_tokens: row
            .try_get::<i64, _>("cached_input_tokens")
            .unwrap_or(0)
            .max(0) as u64,
        cached_creation_tokens: row
            .try_get::<i64, _>("cached_creation_tokens")
            .unwrap_or(0)
            .max(0) as u64,
        cost_micros: row.try_get::<i64, _>("cost_micros").unwrap_or(0).max(0) as u64,
        ttft_ms: row.try_get::<f64, _>("ttft_ms").unwrap_or(0.0).max(0.0) as u64,
        tps: row.try_get::<f64, _>("tps").unwrap_or(0.0),
        wall_ms,
        generation_ms: row.try_get::<i64, _>("generation_ms").unwrap_or(0).max(0) as u64,
        active_ms: wall_ms,
        idle_ms: runtime_ms.saturating_sub(wall_ms),
        runtime_ms,
        turns: row.try_get::<i64, _>("turns").unwrap_or(0).max(0) as u64,
    }
}

fn provenance_label(source: UsageProvenance) -> &'static str {
    match source {
        UsageProvenance::SelfMetered => "self_metered",
        UsageProvenance::ProxyReported => "proxy_reported",
    }
}

fn cost_source_label(source: CostSource) -> &'static str {
    match source {
        CostSource::HarnessReported => "harness_reported",
        CostSource::PriceTable => "price_table",
        CostSource::ProxyReported => "proxy_reported",
        CostSource::Unknown => "unknown",
    }
}

/// One stored skill sync entry, including its sealed bundle.
#[derive(Clone, Debug, FromRow)]
pub struct SkillEntryRow {
    /// Owner.
    pub user_id: Uuid,
    /// Registry id.
    pub skill_id: String,
    /// Skill name.
    pub name: String,
    /// Skill description.
    pub description: String,
    /// Content version hash.
    pub version: String,
    /// Serialised version vector.
    pub vector_json: String,
    /// ETag of this entry.
    pub etag: String,
    /// Tombstone flag.
    pub deleted: bool,
    /// Envelope nonce wrapping the DEK.
    pub dek_nonce: Vec<u8>,
    /// Wrapped DEK.
    pub wrapped_dek: Vec<u8>,
    /// Payload nonce.
    pub nonce: Vec<u8>,
    /// Encrypted bundle payload.
    pub ciphertext: Vec<u8>,
    /// Sender's wall clock.
    pub updated_at: DateTime<Utc>,
    /// Server receive time, for diagnostics only.
    pub server_updated_at: DateTime<Utc>,
    /// Commit-ordered per-user sequence, used as the pull cursor.
    pub sync_seq: i64,
    /// The shared on/off choice (a JSON map of harness slug to bool), when
    /// someone made one (ADR-135).
    pub enablement_json: Option<String>,
    /// When that choice was made.
    pub enablement_at: Option<DateTime<Utc>>,
}

/// What connect answers a library sync with while the account's sync
/// switch is off, or moved since the daemon read it (ADR-135).
pub fn library_sync_refused() -> AppError {
    AppError::forbidden_hint(
        rein_protocol::LIBRARY_SYNC_OFF,
        "sync is off for this account, or was switched since this machine read it",
        "Turn on Sync skills and MCP servers in Settings → Account",
    )
}

/// Input for [`Store::upsert_skill_entry_in`].
#[derive(Clone, Debug)]
pub struct NewSkillEntry<'a> {
    /// Registry id.
    pub skill_id: &'a str,
    /// Skill name.
    pub name: &'a str,
    /// Skill description.
    pub description: &'a str,
    /// Content version.
    pub version: &'a str,
    /// Serialised version vector.
    pub vector_json: &'a str,
    /// ETag computed by the handler.
    pub etag: &'a str,
    /// Tombstone flag.
    pub deleted: bool,
    /// Sealed bundle.
    pub sealed: SealedSecret,
    /// Sender's wall clock.
    pub updated_at: DateTime<Utc>,
}

/// A skill pull as served (ADR-135): every part read in one transaction
/// under the sync switch at `revision`.
#[derive(Clone, Debug)]
pub struct SkillPullServed {
    /// The entries changed since the cursor.
    pub rows: Vec<SkillEntryRow>,
    /// The cursor to resume from.
    pub cursor: Option<i64>,
    /// The account's open conflicts.
    pub conflicts: Vec<SkillConflictRow>,
    /// The switch revision it was served under.
    pub revision: i64,
}

/// One sync conflict row.
#[derive(Clone, Debug, FromRow)]
pub struct SkillConflictRow {
    /// Row id.
    pub id: i64,
    /// Registry id.
    pub skill_id: String,
    /// Version kept by the server.
    pub local_version: Option<String>,
    /// Version that lost.
    pub remote_version: String,
    /// Why it lost.
    pub reason: String,
    /// Detection time.
    pub created_at: DateTime<Utc>,
}

impl Store {
    /// Starts the transaction one pushed entry's content is decided and
    /// written in (ADR-135): it holds the account's sync switch at
    /// `revision` ([`Self::library_sync_gate_in`]) until it commits, so
    /// the entry and any conflict it records are stored together, and only
    /// while the switch is on at that revision.
    pub async fn skill_write(
        &self,
        user_id: Uuid,
        revision: Option<i64>,
    ) -> Result<Transaction<'_, Postgres>> {
        let mut tx = self.pool.begin().await?;
        Self::library_sync_gate_in(&mut tx, user_id, revision).await?;
        Ok(tx)
    }

    /// One stored skill entry, read inside `tx`.
    pub async fn skill_entry_in(
        tx: &mut Transaction<'_, Postgres>,
        user_id: Uuid,
        skill_id: &str,
    ) -> Result<Option<SkillEntryRow>> {
        sqlx::query_as::<_, SkillEntryRow>(
            "SELECT user_id, skill_id, name, description, version, vector_json, etag,
                    deleted, dek_nonce, wrapped_dek, nonce, ciphertext, updated_at,
                    server_updated_at, sync_seq, enablement_json, enablement_at
               FROM skill_sync_entries WHERE user_id = $1 AND skill_id = $2",
        )
        .bind(user_id)
        .bind(skill_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(Into::into)
    }

    /// Every entry after `since` in commit order, or all entries when `since`
    /// is `None`.
    pub async fn skill_entries_since(
        &self,
        user_id: Uuid,
        since: Option<i64>,
    ) -> Result<Vec<SkillEntryRow>> {
        let mut tx = self.pool.begin().await?;
        let rows = Self::skill_entries_since_in(&mut tx, user_id, since).await?;
        tx.commit().await?;
        Ok(rows)
    }

    /// [`Self::skill_entries_since`] inside `tx`.
    async fn skill_entries_since_in(
        tx: &mut Transaction<'_, Postgres>,
        user_id: Uuid,
        since: Option<i64>,
    ) -> Result<Vec<SkillEntryRow>> {
        sqlx::query_as::<_, SkillEntryRow>(
            "SELECT user_id, skill_id, name, description, version, vector_json, etag,
                    deleted, dek_nonce, wrapped_dek, nonce, ciphertext, updated_at,
                    server_updated_at, sync_seq, enablement_json, enablement_at
               FROM skill_sync_entries
              WHERE user_id = $1 AND ($2::bigint IS NULL OR sync_seq > $2)
              ORDER BY sync_seq",
        )
        .bind(user_id)
        .bind(since)
        .fetch_all(&mut **tx)
        .await
        .map_err(Into::into)
    }

    /// Inserts or replaces one entry inside `tx`.
    ///
    /// The entry's cursor is a per-user sequence taken under the user's clock
    /// row lock. Because that lock is held until the transaction commits,
    /// sequence order is commit order: a pull can never observe a later
    /// sequence while an earlier one is still uncommitted, which is what makes
    /// the cursor safe under concurrent pushes.
    pub async fn upsert_skill_entry_in(
        tx: &mut Transaction<'_, Postgres>,
        user_id: Uuid,
        device_id: Option<Uuid>,
        entry: &NewSkillEntry<'_>,
    ) -> Result<()> {
        let sync_seq = sqlx::query_scalar::<_, i64>(
            "INSERT INTO skill_sync_clock (user_id, last_seq) VALUES ($1, 1)
             ON CONFLICT (user_id) DO UPDATE SET last_seq = skill_sync_clock.last_seq + 1
             RETURNING last_seq",
        )
        .bind(user_id)
        .fetch_one(&mut **tx)
        .await?;

        sqlx::query(
            "INSERT INTO skill_sync_entries
                (user_id, skill_id, name, description, version, vector_json, etag, deleted,
                 dek_nonce, wrapped_dek, nonce, ciphertext, updated_at, server_updated_at,
                 updated_by_device, sync_seq)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13, now(), $14, $15)
             ON CONFLICT(user_id, skill_id) DO UPDATE SET
                name = excluded.name,
                description = excluded.description,
                version = excluded.version,
                vector_json = excluded.vector_json,
                etag = excluded.etag,
                deleted = excluded.deleted,
                dek_nonce = excluded.dek_nonce,
                wrapped_dek = excluded.wrapped_dek,
                nonce = excluded.nonce,
                ciphertext = excluded.ciphertext,
                updated_at = excluded.updated_at,
                server_updated_at = now(),
                updated_by_device = excluded.updated_by_device,
                sync_seq = excluded.sync_seq",
        )
        .bind(user_id)
        .bind(entry.skill_id)
        .bind(entry.name)
        .bind(entry.description)
        .bind(entry.version)
        .bind(entry.vector_json)
        .bind(entry.etag)
        .bind(entry.deleted)
        .bind(&entry.sealed.dek_nonce)
        .bind(&entry.sealed.wrapped_dek)
        .bind(&entry.sealed.nonce)
        .bind(&entry.sealed.ciphertext)
        .bind(entry.updated_at)
        .bind(device_id)
        .bind(sync_seq)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Merges a pushed on/off choice into the skill's, harness by harness
    /// (ADR-135): for each harness the latest choice wins, a tie going to
    /// the push ([`SkillEnablement::merge`]). When anything changed, the
    /// entry moves to the end of the user's sequence so every other machine
    /// pulls it. Only while the sync switch is on at `revision`
    /// ([`Self::library_sync_gate_in`]). Returns whether anything changed. A
    /// tombstone or an unknown skill takes no choice.
    pub async fn set_skill_enablement(
        &self,
        user_id: Uuid,
        skill_id: &str,
        incoming: &SkillEnablement,
        revision: Option<i64>,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;
        Self::library_sync_gate_in(&mut tx, user_id, revision).await?;
        // The clock first, as a content write takes it, so the two never
        // wait on each other's locks in opposite order; the cursor stays
        // commit-ordered.
        let sync_seq = sqlx::query_scalar::<_, i64>(
            "INSERT INTO skill_sync_clock (user_id, last_seq) VALUES ($1, 1)
             ON CONFLICT (user_id) DO UPDATE SET last_seq = skill_sync_clock.last_seq + 1
             RETURNING last_seq",
        )
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
        let stored = sqlx::query_scalar::<_, Option<String>>(
            "SELECT enablement_json FROM skill_sync_entries
              WHERE user_id = $1 AND skill_id = $2 AND NOT deleted
              FOR UPDATE",
        )
        .bind(user_id)
        .bind(skill_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(stored) = stored else {
            // No such skill, or a tombstone: the clock goes back.
            tx.rollback().await?;
            return Ok(false);
        };
        let mut merged = SkillEnablement {
            harnesses: stored
                .and_then(|json| serde_json::from_str(&json).ok())
                .unwrap_or_default(),
        };
        if !merged.merge(incoming) {
            tx.rollback().await?;
            return Ok(false);
        }
        let json = serde_json::to_string(&merged.harnesses)
            .map_err(|_| AppError::internal("serialise skill enablement"))?;
        sqlx::query(
            "UPDATE skill_sync_entries
                SET enablement_json = $3, enablement_at = $4, sync_seq = $5,
                    server_updated_at = now()
              WHERE user_id = $1 AND skill_id = $2",
        )
        .bind(user_id)
        .bind(skill_id)
        .bind(json)
        .bind(merged.latest())
        .bind(sync_seq)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Unresolved conflicts for one user.
    pub async fn skill_conflicts(&self, user_id: Uuid) -> Result<Vec<SkillConflictRow>> {
        let mut tx = self.pool.begin().await?;
        let conflicts = Self::skill_conflicts_in(&mut tx, user_id).await?;
        tx.commit().await?;
        Ok(conflicts)
    }

    /// [`Self::skill_conflicts`] inside `tx`.
    async fn skill_conflicts_in(
        tx: &mut Transaction<'_, Postgres>,
        user_id: Uuid,
    ) -> Result<Vec<SkillConflictRow>> {
        sqlx::query_as::<_, SkillConflictRow>(
            "SELECT id, skill_id, local_version, remote_version, reason, created_at
               FROM skill_sync_conflicts
              WHERE user_id = $1 AND resolved_at IS NULL
              ORDER BY created_at DESC, id DESC",
        )
        .bind(user_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(Into::into)
    }

    /// Records one sync conflict inside `tx`: the push's content
    /// transaction ([`Self::skill_write`]), so a push whose switch revision
    /// went stale records none.
    pub async fn record_skill_conflict_in(
        tx: &mut Transaction<'_, Postgres>,
        user_id: Uuid,
        skill_id: &str,
        local_version: Option<&str>,
        remote_version: &str,
        reason: &str,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO skill_sync_conflicts
                (user_id, skill_id, local_version, remote_version, reason)
             VALUES ($1,$2,$3,$4,$5)",
        )
        .bind(user_id)
        .bind(skill_id)
        .bind(local_version)
        .bind(remote_version)
        .bind(reason)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Reads the entries changed since `since` together with the cursor the
    /// client must resume from.
    ///
    /// The cursor is derived from the rows returned, never from a second query:
    /// a push that commits between two reads would otherwise advance the
    /// cursor past a row this pull did not include, and the client would skip
    /// it forever. With no rows the cursor is `since` unchanged.
    pub async fn skill_pull(
        &self,
        user_id: Uuid,
        since: Option<i64>,
    ) -> Result<(Vec<SkillEntryRow>, Option<i64>)> {
        let served = self.skill_pull_served(user_id, since).await?;
        Ok((served.rows, served.cursor))
    }

    /// [`Self::skill_pull`] together with the open conflicts and the sync
    /// switch revision it was served under (ADR-135). The switch is read
    /// first, `FOR SHARE`, in the transaction that reads the entries and
    /// the conflicts: a switch write waits until both are read, so all of
    /// the answer belongs to exactly that revision. Refused while the
    /// switch is off.
    pub async fn skill_pull_served(
        &self,
        user_id: Uuid,
        since: Option<i64>,
    ) -> Result<SkillPullServed> {
        let mut tx = self.pool.begin().await?;
        let (on, revision) = sqlx::query_as::<_, (bool, i64)>(
            "SELECT library_sync, library_sync_revision FROM users WHERE id = $1 FOR SHARE",
        )
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
        if !on {
            return Err(library_sync_refused());
        }
        let rows = Self::skill_entries_since_in(&mut tx, user_id, since).await?;
        let conflicts = Self::skill_conflicts_in(&mut tx, user_id).await?;
        tx.commit().await?;
        let cursor = rows.iter().map(|row| row.sync_seq).max().or(since);
        Ok(SkillPullServed {
            rows,
            cursor,
            conflicts,
            revision,
        })
    }

    /// The newest commit-ordered sequence, used as the pull cursor.
    pub async fn skill_cursor(&self, user_id: Uuid) -> Result<Option<i64>> {
        sqlx::query_scalar::<_, Option<i64>>(
            "SELECT MAX(sync_seq) FROM skill_sync_entries WHERE user_id = $1",
        )
        .bind(user_id)
        .fetch_one(&self.pool)
        .await
        .map_err(Into::into)
    }
}

fn resolve_device_scopes(links: &[(Vec<String>, String)]) -> Vec<PairScope> {
    let paired: Vec<&Vec<String>> = links
        .iter()
        .filter(|(_, origin)| origin != "account")
        .map(|(scopes, _)| scopes)
        .collect();
    let mut scopes = if paired.is_empty() {
        PairScope::DEFAULT.to_vec()
    } else {
        paired.iter().flat_map(|row| parse_scopes(row)).collect()
    };
    scopes.extend(
        links
            .iter()
            .filter(|(_, origin)| origin == "account")
            .flat_map(|(row, _)| parse_scopes(row)),
    );
    PairScope::normalize(scopes)
}

async fn device_scopes_in<'e, E>(executor: E, device_id: Uuid) -> Result<Vec<PairScope>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let links: Vec<(Vec<String>, String)> =
        sqlx::query_as("SELECT scopes, origin FROM machine_devices WHERE device_id = $1")
            .bind(device_id)
            .fetch_all(executor)
            .await?;
    Ok(resolve_device_scopes(&links))
}

async fn token_scopes_in<'e, E>(executor: E, device_id: Uuid) -> Result<Vec<String>>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    Ok(scope_strings(&device_scopes_in(executor, device_id).await?))
}

/// Whether a device has been revoked.
///
/// The device row decides, not a session's `revoke_reason`: a session ended
/// earlier by sign-out or refresh reuse keeps its own reason when the device is
/// revoked later, and its holder must still learn the device is gone.
async fn device_revoked_in<'e, E>(executor: E, device_id: Uuid) -> Result<bool>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let revoked: Option<bool> =
        sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM devices WHERE id = $1")
            .bind(device_id)
            .fetch_optional(executor)
            .await?;
    Ok(revoked.unwrap_or(false))
}

/// The answer to a token or refresh token whose device was revoked.
///
/// It names the cause rather than a generic `session_revoked` or
/// `invalid_grant`, so the client knows its key will never be accepted again
/// and replaces it instead of retrying or signing in with the same key.
pub fn revoked_device_session_error() -> AppError {
    AppError::unauthorized("device_revoked", "device was revoked")
}

/// The refusal for a proof key whose device was revoked. Sign-in start and
/// completion share it so a client sees the same code either way and knows to
/// generate a new key.
pub fn revoked_key_error() -> AppError {
    AppError::forbidden("device_revoked", "device was revoked; register a new key")
}

/// Inserts or reuses a device within a transaction.
/// Registers (or reuses) a device for `user_id`, and its machine when it is a
/// daemon, inside `tx`. Shared by every sign-in path.
///
/// A computer's enrolment reconciles the account's links in the same
/// transaction, under the account's link lock (ADR-097), and returns the
/// machines whose links changed for the caller to mark once it commits. A
/// client device is linked when its session is issued: a link needs one.
async fn register_device_in(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    new_device: &NewDevice,
) -> Result<(DeviceRow, Vec<Uuid>)> {
    // The account-link lock comes before any row lock, as everywhere.
    lock_account_links(tx, user_id).await?;
    let device = upsert_device_in(tx, user_id, new_device).await?;
    let mut relinked = Vec::new();
    if new_device.kind == ConnectDeviceKind::Daemon {
        attach_daemon_machine(tx, user_id, &device, new_device).await?;
        relinked = reconcile_account_links_locked(tx, user_id).await?;
    }
    let device = sqlx::query_as::<_, DeviceRow>(
        "SELECT id, user_id, machine_id, kind, name, proof_public_key,
         noise_static_public_key, platform, last_seen, revoked_at, created_at
         FROM devices WHERE id = $1",
    )
    .bind(device.id)
    .fetch_one(&mut **tx)
    .await?;
    Ok((device, relinked))
}

/// Inserts a new session family and returns it with its refresh token.
async fn insert_session<'e, E>(
    executor: E,
    config: &Config,
    user_id: Uuid,
    device_id: Uuid,
    user_agent: Option<&str>,
    ip: Option<&str>,
) -> Result<(SessionRow, String)>
where
    E: sqlx::PgExecutor<'e>,
{
    let refresh = random_b64(32);
    let expires_at = Utc::now() + config.refresh_ttl();
    let row = sqlx::query_as::<_, SessionRow>(
        "INSERT INTO sessions (id, family_id, user_id, device_id, refresh_hash, access_jti,
         expires_at, user_agent, ip)
         VALUES ($1,$2,$3,$4,$5,$6, $7, $8, $9)
         RETURNING id, family_id, user_id, device_id, refresh_hash, access_jti, issued_at,
         expires_at, rotated_at, replaced_by, successor_secret, revoked_at, revoke_reason",
    )
    .bind(Uuid::now_v7())
    .bind(Uuid::now_v7())
    .bind(user_id)
    .bind(device_id)
    .bind(hash_refresh_token(&refresh))
    .bind(Uuid::now_v7())
    .bind(expires_at)
    .bind(user_agent)
    .bind(ip)
    .fetch_one(executor)
    .await?;
    Ok((row, refresh))
}

/// Whether two device-grant user codes are the same, ignoring case, dashes
/// and spaces, compared in constant time.
/// A device code as compared: upper case, without dashes or whitespace.
pub fn normalized_user_code(code: &str) -> String {
    code.chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .flat_map(char::to_uppercase)
        .collect()
}

pub fn user_codes_match(stored: &str, given: &str) -> bool {
    use subtle::ConstantTimeEq as _;
    let normalize = |code: &str| -> Vec<u8> {
        code.chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .flat_map(char::to_uppercase)
            .collect::<String>()
            .into_bytes()
    };
    let (stored, given) = (normalize(stored), normalize(given));
    !stored.is_empty() && bool::from(stored.ct_eq(&given))
}

/// Revokes one device inside the caller's transaction, which already holds
/// the account-link lock: the device, its links, push registrations and
/// sessions. Returns the machines whose daemons must be told. The caller
/// reconciles the account's links once, after every device it revokes.
async fn revoke_device_in(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    device_id: Uuid,
) -> Result<Vec<Uuid>> {
    let device = sqlx::query_as::<_, DeviceRow>(
        "SELECT id, user_id, machine_id, kind, name, proof_public_key,
         noise_static_public_key, platform, last_seen, revoked_at, created_at
         FROM devices WHERE id = $1 AND user_id = $2 FOR UPDATE",
    )
    .bind(device_id)
    .bind(user_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(|| AppError::not_found("device_not_found", "device does not exist"))?;
    if device.revoked_at.is_some() {
        return Err(AppError::conflict(
            "device_revoked",
            "device is already revoked",
        ));
    }
    let mut machine_ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT machine_id FROM machine_devices WHERE device_id = $1")
            .bind(device_id)
            .fetch_all(&mut **tx)
            .await?;
    if let Some(machine_id) = device.machine_id {
        machine_ids.push(machine_id);
    }
    machine_ids.sort_unstable();
    machine_ids.dedup();

    sqlx::query("UPDATE devices SET revoked_at = now() WHERE id = $1")
        .bind(device_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM device_approvals WHERE device_id = $1")
        .bind(device_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM machine_devices WHERE device_id = $1")
        .bind(device_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM push_devices WHERE user_id = $1 AND device_id = $2")
        .bind(user_id)
        .bind(device_id.to_string())
        .execute(&mut **tx)
        .await?;
    // MCP packets sealed to this machine, and those it sealed for others,
    // go in the same transaction (ADR-136): a revoked machine is never
    // served another packet, and what it sent stops counting as delivered,
    // so the recipients' needs come back and a machine that still holds the
    // values seals them again.
    sqlx::query(
        "DELETE FROM mcp_sync_packets WHERE recipient_device_id = $1 OR sender_device_id = $1",
    )
    .bind(device_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "DELETE FROM mcp_sync_confirmations
          WHERE recipient_device_id = $1 OR sender_device_id = $1",
    )
    .bind(device_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM mcp_sync_opens WHERE device_id = $1 OR sender_device_id = $1")
        .bind(device_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM mcp_sync_receivers WHERE device_id = $1")
        .bind(device_id)
        .execute(&mut **tx)
        .await?;
    // Vault key wraps to and from it go in the same transaction (ADR-248).
    crate::vault_sync::revoke_device_wraps_in(tx, device_id).await?;
    sqlx::query(
        "UPDATE sessions SET revoked_at = now(), revoke_reason = 'device_revoked'
         WHERE device_id = $1 AND revoked_at IS NULL",
    )
    .bind(device_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "INSERT INTO presence (device_id, user_id, machine_id, status, last_seen_at, updated_at)
         VALUES ($1, $2, $3, 'offline', now(), now())
         ON CONFLICT (device_id) DO UPDATE SET status = 'offline', last_seen_at = now(),
         updated_at = now()",
    )
    .bind(device_id)
    .bind(user_id)
    .bind(device.machine_id)
    .execute(&mut **tx)
    .await?;
    Ok(machine_ids)
}

/// Records that the desktop app `approver` runs on the computer whose daemon
/// it just signed in (ADR-096, ADR-100), so device lists show them as one
/// computer. Only the app's own computer can be approved from it, so this is
/// a fact about where the app runs, not a grant: nothing reads it to decide
/// access. An approver that is not a live desktop device of the account, or
/// a daemon without a machine, changes nothing.
async fn set_host_machine_in(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    approver: Uuid,
    daemon: &DeviceRow,
) -> Result<()> {
    let Some(machine_id) = daemon.machine_id else {
        return Ok(());
    };
    sqlx::query(
        "UPDATE devices SET host_machine_id = $3
         WHERE id = $1 AND user_id = $2 AND kind = 'desktop' AND revoked_at IS NULL",
    )
    .bind(approver)
    .bind(user_id)
    .bind(machine_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn upsert_device_in(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    new_device: &NewDevice,
) -> Result<DeviceRow> {
    let existing = sqlx::query_as::<_, DeviceRow>(
        "SELECT id, user_id, machine_id, kind, name, proof_public_key,
         noise_static_public_key, platform, last_seen, revoked_at, created_at
         FROM devices WHERE proof_public_key = $1 FOR UPDATE",
    )
    .bind(&new_device.proof_public_key)
    .fetch_optional(&mut **tx)
    .await?;

    if let Some(device) = existing {
        if device.user_id != user_id {
            return Err(AppError::forbidden(
                "device_key_claimed",
                "device key belongs to another account",
            ));
        }
        if device.revoked_at.is_some() {
            return Err(revoked_key_error());
        }
        return sqlx::query_as::<_, DeviceRow>(
            "UPDATE devices
             SET name = CASE WHEN name_set_by_person THEN name ELSE $2 END, kind = $3,
             noise_static_public_key = COALESCE($4, noise_static_public_key),
             platform = COALESCE($5, platform), last_seen = now()
             WHERE id = $1
             RETURNING id, user_id, machine_id, kind, name, proof_public_key,
             noise_static_public_key, platform, last_seen, revoked_at, created_at",
        )
        .bind(device.id)
        .bind(&new_device.name)
        .bind(new_device.kind.as_str())
        .bind(&new_device.noise_static_public_key)
        .bind(&new_device.platform)
        .fetch_one(&mut **tx)
        .await
        .map_err(Into::into);
    }

    let id = Uuid::now_v7();
    sqlx::query_as::<_, DeviceRow>(
        "INSERT INTO devices
         (id, user_id, kind, name, proof_public_key, noise_static_public_key, platform, last_seen)
         VALUES ($1,$2,$3,$4,$5,$6,$7, now())
         RETURNING id, user_id, machine_id, kind, name, proof_public_key,
         noise_static_public_key, platform, last_seen, revoked_at, created_at",
    )
    .bind(id)
    .bind(user_id)
    .bind(new_device.kind.as_str())
    .bind(&new_device.name)
    .bind(&new_device.proof_public_key)
    .bind(&new_device.noise_static_public_key)
    .bind(&new_device.platform)
    .fetch_one(&mut **tx)
    .await
    .map_err(Into::into)
}

/// Creates or updates the machine owned by a daemon device.
async fn attach_daemon_machine(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
    device: &DeviceRow,
    new_device: &NewDevice,
) -> Result<Uuid> {
    let machine_name = new_device
        .machine_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&new_device.name);

    // A machine is found by its own daemon, or by name only when no live
    // daemon holds it (none, revoked, or no live session): two computers
    // whose default names match, such as two PCs' "Ubuntu" WSL distributions,
    // each keep their own machine instead of the newcomer taking the other's.
    let existing: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "SELECT m.id, m.daemon_device_id FROM machines m
         WHERE m.user_id = $1 AND (m.daemon_device_id = $2 OR (m.name = $3 AND NOT EXISTS (
             SELECT 1 FROM devices d WHERE d.id = m.daemon_device_id AND d.revoked_at IS NULL
             AND EXISTS (SELECT 1 FROM sessions s WHERE s.device_id = d.id
                 AND s.revoked_at IS NULL AND s.expires_at > now())
         )))
         ORDER BY (m.daemon_device_id = $2) DESC LIMIT 1 FOR UPDATE OF m",
    )
    .bind(user_id)
    .bind(device.id)
    .bind(machine_name)
    .fetch_optional(&mut **tx)
    .await?;

    let machine_id = match existing {
        // The name stays the machine's own (ADR-141). Found by its daemon,
        // this is the computer signing in again, and a person may have
        // renamed it through rein-connect meanwhile: the daemon takes that
        // name, or pushes one made on the computer, once it is in. Found by
        // name, the name is the same.
        Some((id, _)) => {
            sqlx::query(
                "UPDATE machines SET daemon_device_id = $2, updated_at = now()
                 WHERE id = $1",
            )
            .bind(id)
            .bind(device.id)
            .execute(&mut **tx)
            .await?;
            id
        }
        None => {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO machines (id, user_id, name, daemon_device_id)
                 VALUES ($1,$2,$3,$4)",
            )
            .bind(id)
            .bind(user_id)
            .bind(machine_name)
            .bind(device.id)
            .execute(&mut **tx)
            .await?;
            id
        }
    };

    sqlx::query("UPDATE devices SET machine_id = $2 WHERE id = $1")
        .bind(device.id)
        .bind(machine_id)
        .execute(&mut **tx)
        .await?;

    let host_name = new_device
        .platform
        .clone()
        .unwrap_or_else(|| "host".to_string());
    sqlx::query(
        "INSERT INTO machine_hosts (id, machine_id, name, kind)
         VALUES ($1,$2,$3,'host') ON CONFLICT (machine_id, name) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(machine_id)
    .bind(host_name)
    .execute(&mut **tx)
    .await?;
    Ok(machine_id)
}

/// A link in effect, on `machine_devices md`: a pairing, or an account link
/// whose device holds a live session (neither revoked nor expired). Only a
/// signed-in device is vouched for by the account (ADR-097).
const LINK_IN_EFFECT: &str = "(md.origin = 'pairing' OR EXISTS (
    SELECT 1 FROM sessions s WHERE s.device_id = md.device_id
    AND s.revoked_at IS NULL AND s.expires_at > now()))";

/// Who an account link is for, on `machines m` and `devices d` of user `$1`
/// (ADR-097): a computer whose daemon admits account devices, and a client
/// device (`desktop`, `mobile`, `web`) of the same account that is not
/// revoked, has a Noise key and holds a live session.
const ACCOUNT_LINK_ELIGIBLE: &str = "m.user_id = $1 AND m.account_links
    AND d.user_id = $1 AND d.kind IN ('desktop', 'mobile', 'web')
    AND d.revoked_at IS NULL AND d.noise_static_public_key IS NOT NULL
    AND EXISTS (SELECT 1 FROM sessions s WHERE s.device_id = d.id
                AND s.revoked_at IS NULL AND s.expires_at > now())
    AND NOT EXISTS (SELECT 1 FROM device_approvals a WHERE a.device_id = d.id)
    AND NOT EXISTS (SELECT 1 FROM device_approvals a JOIN devices dd ON dd.id = a.device_id
                    WHERE dd.machine_id = m.id AND dd.kind = 'daemon')";

/// The scopes an account link carries (ADR-097): the default grant, which is
/// every scope (ADR-289). Migration 0025 raised the links written before that.
fn account_link_scopes() -> Vec<String> {
    scope_strings(&PairScope::DEFAULT)
}

/// Takes the account's link lock for the rest of `tx`.
///
/// Every transaction that changes who is linked, or reconciles the links,
/// holds it, so two of them for one account run one after the other and the
/// second sees what the first committed: a phone signing in and its computer
/// enrolling at the same moment cannot both miss each other. It is taken
/// before any row lock in the transaction, so it cannot deadlock against
/// one. Taking it again in the same transaction does not wait.
async fn lock_account_links(tx: &mut Transaction<'_, Postgres>, user_id: Uuid) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('account_links:' || $1)::bigint)")
        .bind(user_id.to_string())
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Brings one account's links in line with who may be linked, under its
/// link lock (ADR-097): one source of truth for every path.
///
/// An account link exists for exactly the eligible pairs
/// ([`ACCOUNT_LINK_ELIGIBLE`]) that have no pairing link: stale ones are
/// deleted, missing ones inserted with the default scopes. A pairing link is
/// never touched, so the owner's chosen scopes stand. Returns the machines
/// whose links changed, for the caller to mark once it commits.
async fn reconcile_account_links_in(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
) -> Result<Vec<Uuid>> {
    lock_account_links(tx, user_id).await?;
    reconcile_account_links_locked(tx, user_id).await
}

/// The caller already holds this account's advisory lock for this transaction.
async fn reconcile_account_links_locked(
    tx: &mut Transaction<'_, Postgres>,
    user_id: Uuid,
) -> Result<Vec<Uuid>> {
    let mut changed: Vec<Uuid> = sqlx::query_scalar(&format!(
        "DELETE FROM machine_devices md USING machines m, devices d
         WHERE md.machine_id = m.id AND md.device_id = d.id AND m.user_id = $1
         AND md.origin = 'account' AND NOT ({ACCOUNT_LINK_ELIGIBLE})
         RETURNING md.machine_id"
    ))
    .bind(user_id)
    .fetch_all(&mut **tx)
    .await?;
    changed.extend(
        sqlx::query_scalar::<_, Uuid>(&format!(
            "INSERT INTO machine_devices (machine_id, device_id, scopes, origin)
             SELECT m.id, d.id, $2, 'account' FROM machines m, devices d
             WHERE {ACCOUNT_LINK_ELIGIBLE}
             ON CONFLICT (machine_id, device_id) DO NOTHING
             RETURNING machine_id"
        ))
        .bind(user_id)
        .bind(account_link_scopes())
        .fetch_all(&mut **tx)
        .await?,
    );
    changed.sort_unstable();
    changed.dedup();
    Ok(changed)
}

/// Builds a presence update.
///
/// `last_seen` keeps its older meaning (the daemon device's last activity);
/// `last_seen_at` and `online_since` are the relay's own view (ADR-089).
pub fn presence_update(
    machine_id: Uuid,
    online: bool,
    last_seen: Option<DateTime<Utc>>,
    last_seen_at: Option<DateTime<Utc>>,
    online_since: Option<DateTime<Utc>>,
) -> PresenceUpdate {
    PresenceUpdate {
        machine_id: machine_id.to_string(),
        online,
        last_seen,
        last_seen_at,
        online_since: online.then_some(online_since).flatten(),
    }
}

/// Builds a user wire type.
pub fn user_to_wire(user: &UserRow) -> ConnectUser {
    ConnectUser {
        id: user.id.to_string(),
        email: user.email.clone(),
        display_name: user.display_name.clone(),
        avatar_url: user.avatar_url.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlapping_hellos_share_a_worker_and_arrivals_during_commit_get_a_fresh_pass() {
        let batches = HelloBatches::default();
        let user = Uuid::now_v7();
        let report = || HelloReport {
            machine: Uuid::now_v7(),
            daemon: Uuid::now_v7(),
            enabled: true,
            done: tokio::sync::oneshot::channel().0,
        };
        for i in 0..20 {
            assert_eq!(batches.enqueue(user, report()), i == 0);
        }
        assert_eq!(batches.next(user).unwrap().len(), 20);
        assert!(!batches.enqueue(user, report()));
        assert!(batches.enqueue(Uuid::now_v7(), report()));
        assert_eq!(batches.next(user).unwrap().len(), 1);
        assert!(batches.next(user).is_none());
        assert!(batches.enqueue(user, report()));
    }

    #[test]
    fn user_codes_match_ignoring_case_dashes_and_spaces_only() {
        assert!(user_codes_match("G795-S6KT", "g795s6kt"));
        assert!(user_codes_match("G795-S6KT", " G795 - S6KT "));
        assert!(!user_codes_match("G795-S6KT", "G795-S6KU"));
        assert!(!user_codes_match("G795-S6KT", "G795-S6K"));
        assert!(!user_codes_match("", ""));
        assert!(!user_codes_match("G795-S6KT", ""));
    }

    #[test]
    fn reuse_inside_the_grace_window_replays_the_successor() {
        let now = Utc::now();
        assert_eq!(
            classify_reuse(None, now, Duration::seconds(30)),
            ReuseDecision::Rotate
        );
        assert_eq!(
            classify_reuse(Some(now - Duration::seconds(5)), now, Duration::seconds(30)),
            ReuseDecision::ReplaySuccessor
        );
        assert_eq!(
            classify_reuse(
                Some(now - Duration::seconds(31)),
                now,
                Duration::seconds(30)
            ),
            ReuseDecision::RevokeFamily
        );
    }
}
