# Contributing

Open an issue before a larger change, so that we agree on the behaviour first. Never put real calendar data, addresses or tokens in issues, tests or fixtures; use `example` domains.

## Build and test

You need a stable Rust toolchain and a C compiler (for SQLite).

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                                            # everything against in-process fakes
```

More tests, all of which run on every pull request:

```sh
cargo test --release --test process -- --nocapture    # size, speed, and being killed at any moment
SOAK_SEEDS=60 SOAK_STEPS=400 cargo test --test soak   # random changes must end without repairs

# On Postgres
docker run -d --name pg -e POSTGRES_PASSWORD=x -p 127.0.0.1:5432:5432 postgres:17-alpine -c max_connections=300
TEST_POSTGRES=postgres://postgres:x@localhost:5432 cargo test --test mirror --test meetings --test google_invitations \
  --test scope --test titles --test calls --test customers --test web --test fixtures -- --test-threads 4

# Against a real Baïkal
docker run -d --name baikal -p 127.0.0.1:18800:80 ckulka/baikal:nginx
docker exec -i baikal bash < tests/baikal_setup.sh
TEST_BAIKAL='http://127.0.0.1:18800/dav.php/calendars/owner/c1/|owner|pw' cargo test --test baikal

# In a browser: this in one terminal,
cargo test --test serve -- --ignored
# and this in another, in tests/e2e
npm install && npx playwright install chromium && npx playwright test
```

An invitation file that is handled wrongly makes a good test: remove everything personal, add it to `tests/fixtures/`, and describe the expected result in `cases.json`.

## Pull requests

- One subject per pull request, with a test that fails without the change.
- Add a line under **Unreleased** in `CHANGELOG.md` if a user would notice the change.
- Never edit a published file in `migrations/`; add a new one. It must work on SQLite and Postgres.

[docs/how-it-works.md](docs/how-it-works.md) shows where things are in the code.

## Releases

1. In a pull request: set the version in `Cargo.toml` (and `Cargo.lock`), `compose/compose.yaml` and `deploy/kustomization.yaml`, and move the **Unreleased** entries in `CHANGELOG.md` under the new version.
2. After merging, tag it: `git tag v0.3.1 && git push origin v0.3.1`.

The tag runs all tests, publishes `ghcr.io/refract99/cal-mirror` for amd64 and arm64, and creates the release with the notes from the changelog. A tag that does not match `Cargo.toml` is refused.
