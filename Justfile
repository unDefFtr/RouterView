set windows-shell := ["cmd.exe", "/D", "/C"]

default:
    @just --list

# Run Axum and Vite together until Ctrl+C or either exits.
dev: deps
    @node scripts/dev.mjs dev

# Run only Axum with the local development database and key.
backend:
    @node scripts/dev.mjs backend

# Run only Vite and its API and WebSocket proxies.
frontend: deps
    @node scripts/dev.mjs frontend

# Issue a one-time setup token through the running backend.
token:
    @cargo run --quiet --locked --package routerview-backend -- admin setup-token

# Install frontend dependencies when the inputs change.
deps:
    @node scripts/dev.mjs deps

# Archive the default development database while offline. Keep the key.
[confirm('Reset the local development database?')]
reset:
    @cargo run --quiet --locked --package routerview-backend --example reset_dev

# Check Rust formatting, Clippy and frontend types.
check: deps
    cargo fmt --all --check
    cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
    pnpm --dir frontend typecheck

# Run backend and frontend tests.
test: deps
    cargo test --workspace --all-targets --all-features --locked
    pnpm --dir frontend test --run

# Build the release binary and static frontend.
build: deps
    cargo build --locked --release --package routerview-backend
    pnpm --dir frontend build
