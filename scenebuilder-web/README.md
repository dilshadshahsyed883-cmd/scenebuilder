# SceneBuilder Web

Independent FastAPI application deployed separately on VPS_1. Its existing
Scene Builder Studio, GPU render receiver, verified MP4 library, Scene Builder Uploader,
Google Drive integrations, and dashboard live in `scenebuilder-web/` of the private Scene Builder monorepo. The
existing VPS_1 Scene website remains unchanged.

**Authentication: standalone bootstrap administrator and managed user accounts.**
Scene SSO is no longer a dependency. No Scene account DB, Scene session,
SSO issuer or VPS1 PR #774 is needed. The bootstrap administrator manages user
accounts, GPU configuration, the central production queue, Dashboard and Uploader.
Regular users can open only Production and Media. Their jobs, Drive source links
and media are owner-scoped within the same shared backend scheduler. Unauthenticated
browser navigation redirects to the local login page.

## Product

Top-level navigation: Dashboard, Scene Builder Studio, Admin.
Scene Builder Studio contains Production, Media, GPU Config, and Scene Builder Uploader
(Sheets Sync, Channels, Upload Engine and Queue).

The dashboard reads real owner-scoped job and uploader stores, not mock stats.
Media must be checksum-verified before copy-link/uploader admission. Legacy
global or ownerless data is quarantined; no admin override or silent migration.

## Standalone login

**Login link:** [https://concat.scenebuilder.online/auth/login](https://concat.scenebuilder.online/auth/login)

Sign in at the website root or the login link. The administrator uses the existing
VPS credentials, creates and disables users and resets passwords in Admin.
Admin login opens Dashboard; managed user login opens Production. Disabled and
password-reset accounts have their sessions revoked. The protected bootstrap admin
cannot be modified through managed-user endpoints.
An already signed-in browser also redirects from the login link to Dashboard;
use a private/incognito window to see the login form without changing that session.

- Only `CONCAT_AUTH_MODE=local-admin` may enable local identity.
- Root-owned private environment contains `CONCAT_ADMIN_USERNAME`,
  `CONCAT_ADMIN_PASSWORD_HASH` (scrypt, not plaintext),
  `CONCAT_ADMIN_SESSION_SECRET`, and separate uploader secrets.
- `GET /auth/login` issues a secure login CSRF nonce.
  `POST /auth/login` verifies the nonce, origin, username/password,
  and applies rate limiting; successful login sets a secure `__Host-`
  session cookie with a hashed/revocable SQLite session record.
- `POST /auth/logout` requires a verified session plus anti-CSRF token;
  local admin may revoke all sessions. Password-hash rotation invalidates
  previously minted sessions.
- Browser identity headers, Scene cookies and foreign owners are rejected.
- Public `GET /healthz` provides minimal unauthenticated health response.

## Offline verification (no VPS writes)

Run these commands from `scenebuilder-web/` within a checkout of the monorepo.

```bash
python -m pip install -e '.[test]'
python -m compileall -q app reused run.py
python -m unittest discover -s tests -p 'test_foundation.py' -v
python -m unittest discover -s tests -p 'test_admin_security.py' -v
python -m unittest discover -s tests -p 'test_reused_*.py' -v
python -m unittest app.modules.concat.test_routes -v
python -m unittest discover -s app/modules/uploader/tests -p 'test_*.py' -v
python -m unittest discover -s tests -p 'test_release_security_contract.py' -v
bash -n deploy/guarded-release.sh
python -m pip wheel --no-deps --wheel-dir /tmp/concat-web-wheel .
```

The integration fixture covers **local admin login -> simulated GPU receiver
chunk -> SHA-verified MP4 -> copied persistent uploader queue -> dashboard ->
logout**, without contacting Salad, Google OAuth or real YouTube. A genuine
GPU/Drive/OAuth acceptance check is required at controlled VPS staging before
claiming full external-service readiness.

## Canonical source of truth (2026-11-22)

**`main` is the sole source of truth for Scene Builder Web.** On 2026-11-22, the complete
`integration/personal-release-20261119` history and implementation were
merged into `main`, preserving the earlier main-only GPU Config cleanup and
the current Salad idle auto-shutdown feature.

- Start new work on short-lived feature/fix branches based on `main`.
- Open pull requests **into `main`**, run essential and security regression
  checks, and merge reviewed changes. Do not make further release commits
  directly to the legacy integration branch.
- Release **only an exact reviewed, Web CI-verified first-parent `main` SHA**.
  Later GPU/EXE-only commits do not invalidate that approval. The entire
  `scenebuilder-web/` Git tree and root `concat-web-*.yml` workflows must match current
  `main`; a change to either requires fresh successful Web essential/security CI.
  Never deploy a feature-branch SHA, legacy integration SHA, or floating label.
- **GitHub Actions is verification only**: no GitHub SSH/Tailscale deployment,
  service restarts, Nginx cutover or secret provisioning. All Scene Builder Web VPS
  staging remains a separate, authorized, manual terminal operation.
- The existing `deploy/manual-integration-release.sh` filename is retained
  for backwards compatibility, but its **branch verification and clone now
  target `main`**. The guard verifies Web component identity and checks out the
  approved commit exactly, without requiring the current repository-wide tip
  to equal the approved SHA.

See [release gates](deploy/RELEASE_GATES.md) for private environment,
preflight, backup/rollback, loopback staging, and separate HTTPS Nginx cutover.
See [Salad Auto Worker](deploy/SALAD_AUTO_WORKER.md) for the verified-Drive
startup gate, adjustable 8%/20s API image-pull check, bounded reallocation and
60-second idle shutdown, without GPU image changes.
See [Salad idle auto-shutdown](deploy/SALAD_IDLE_AUTOSTOP.md) for the opt-in
1–60 minute timer (default 5) and required dedicated group identifiers.

## Main-only guarded VPS staging

After both Web GitHub checks pass on a reviewed `main` commit, use its exact
40-hex SHA (even if unrelated GPU/EXE commits have advanced `main`) in the VPS terminal. This stages only Scene Builder Web's isolated loopback
service with a private database/config backup and rollback-aware smoke tests.
It does **not** modify the public Nginx site, other VPS services or Salad
GPU image; public HTTPS cutover requires separate checks and authorization.

```bash
SHA='<exact-reviewed-40-hex-main-SHA>'
WORK=$(mktemp -d)
sudo git clone --no-checkout --single-branch --branch main https://github.com/dilshadshahsyed883-cmd/scenebuilder.git "$WORK" &&
sudo git -C "$WORK" checkout --detach "$SHA" &&
[ "$(sudo git -C "$WORK" rev-parse HEAD)" = "$SHA" ] &&
sudo bash "$WORK/scenebuilder-web/deploy/manual-integration-release.sh" "$SHA" preflight
# Only after preflight is approved, use the same command with stage instead of preflight.
```

The private repository requires existing authorized Git read access for the terminal user and root's guarded clone. Never put tokens in command-line URLs or logs.

No passwords, hashes, API keys or secrets belong in GitHub or chat. Private
credential bootstrap runs only in the VPS terminal.

## Historical Nginx audit (2026-11-19; reverify before staging)

The 2026-11-19 audit observed a root-owned Scene Builder placeholder
`/etc/nginx/sites-available/concat-web.conf`, linked from
`sites-enabled`. Its HTTPS `/healthz` returns a static HTTP 200 and is
**not** proof that Scene Builder is running. The exact file fingerprint is documented
in `docs/NGINX_ROUTING_AUDIT_20261119.md`.

After an exact-SHA main release is staged and its independent loopback
health/login/401 gates pass, use only `deploy/nginx-adopt-existing.py`
with `audit`, then manually `activate <same-SHA>`. The utility backs up
the existing Scene Builder site and surgically substitutes only the HTTPS
`location /` with `deploy/nginx-proxy-location.conf`, preserving port-80
redirects, ACME, certificate config and other sites. It tests Nginx and
reverts the single Scene Builder file on failed post-cutover checks. It has an explicit
`rollback <same-SHA>` operation.

**Do not use** `deploy/nginx-cutover.sh activate` on this VPS: that tool is
for a new, absent Scene Builder virtual host and intentionally refuses the existing
site. The integration staging archive includes `deploy/` so the existing-site
adoption utility is present under `/srv/concat-web/current/deploy/`.

## Clip Extractor (Phase 1)

Sidebar tab **Clip Extractor** (`/clip-extractor`) for every signed-in user.
Import a Supporting (`S#C#`) or B-Roll (descriptive names) JSON — mixed
files are rejected — and clips are cut on the VPS (1080p30 CFR, parallel 2,
retry 1, B-Roll Smart / Supporting Accurate), cached per owner, and
downloaded as one ZIP (`Supporting/` or `B-Roll/` + `extraction-report.json`).
Jobs and unreferenced cache older than 7 days are cleaned automatically.

YouTube downloads use the ClipCutter VPS pattern: proxy-routed yt-dlp
(`/opt/clipcutter-ytdlp/bin` runtime + deno when present), private 0600
yt-dlp config, proxy environment for the subprocess, default then
`tv,web_safari` client attempts, sanitized failure messages. An admin can also set the proxy from the page's **Proxy Settings**
popup (on/off, masked URL, Test Proxy, Save, Clear); it is stored in
`proxy.json` (mode 0600) under the Clip Extractor data root, never in
git, and the saved value is never shown back. A saved popup setting
governs over the environment sources below. Otherwise configure
exactly one proxy source in the service environment file (names only,
never commit values):

- `CLIP_EXTRACTOR_PROXY_URL` — full proxy URL, or
- `CLIP_EXTRACTOR_PROXY_DB` + `CLIP_EXTRACTOR_PROXY_OWNER` — read the
  active profile from ClipCutterWeb's `requests.sqlite3` (read-only;
  the service user needs read permission on that file), or
- existing `HTTPS_PROXY` in the service environment.

`ffmpeg` must be installed on the VPS (`/usr/bin/ffmpeg`). Optional:
`CLIP_EXTRACTOR_DATA_ROOT`, `CLIP_EXTRACTOR_MIN_FREE_MB`.
