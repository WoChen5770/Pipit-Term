#!/usr/bin/env bash
# Type-check the real Windows security boundary without a Windows C/SQLite SDK.
# This checks API integration; it does not substitute for a Windows Hello UI test.
set -euo pipefail
pipit_repo_root="$(cd -- "$(dirname -- "$0")/.." && pwd)"
pipit_check_dir="$(mktemp -d "${TMPDIR:-/tmp}/pipit-biometric-check.XXXXXX")"
trap 'rm -rf "$pipit_check_dir"' EXIT
cat > "$pipit_check_dir/Cargo.toml" <<'TOML'
[package]
name = "pipit-biometric-platform-check"
version = "0.1.0"
edition = "2024"

[lib]
path = "lib.rs"

[dependencies]
aes-gcm = "0.10"
argon2 = "0.5"
dirs = "6.0"
rand = "0.8"
serde = { version = "1.0", features = ["derive"] }
sha2 = "0.10"
thiserror = "2.0"
uuid = { version = "1.16", features = ["v4", "serde"] }
zeroize = { version = "1.8", features = ["derive"] }
windows = { version = "0.62", features = ["Security_Credentials", "Security_Cryptography", "Storage_Streams", "Win32_System_WinRT"] }
TOML
cat >> "$pipit_check_dir/Cargo.toml" <<TOML

[dependencies.pipit-core]
path = "$pipit_repo_root/crates/pipit-core"
TOML
cat > "$pipit_check_dir/lib.rs" <<RUST
#[path = "$pipit_repo_root/crates/pipit-vault/src/error.rs"]
pub mod error;
pub use error::{VaultError, VaultResult};
#[path = "$pipit_repo_root/crates/pipit-vault/src/crypto.rs"]
pub mod crypto;
pub use crypto::VaultCrypto;
#[path = "$pipit_repo_root/crates/pipit-vault/src/biometric.rs"]
pub mod biometric;
RUST
cp "$pipit_repo_root/Cargo.lock" "$pipit_check_dir/Cargo.lock"
cargo check --manifest-path "$pipit_check_dir/Cargo.toml" --target x86_64-pc-windows-msvc --target-dir "$pipit_repo_root/target/biometric-platform-check" --offline
