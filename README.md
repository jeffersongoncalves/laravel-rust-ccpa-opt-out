![Laravel Rust CCPA Opt-Out](banners/laravel-rust-ccpa-opt-out.png)

# Laravel Rust CCPA Opt-Out

[![Release](https://img.shields.io/github/v/release/jeffersongoncalves/laravel-rust-ccpa-opt-out?style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-ccpa-opt-out/releases)
[![Tests](https://img.shields.io/github/actions/workflow/status/jeffersongoncalves/laravel-rust-ccpa-opt-out/tests.yml?branch=main&label=tests&style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-ccpa-opt-out/actions/workflows/tests.yml)
[![License](https://img.shields.io/github/license/jeffersongoncalves/laravel-rust-ccpa-opt-out?style=flat-square)](LICENSE.md)

CCPA/CPRA opt-outs for [Laravel for Rust](https://laravel.com/rust): an append-only ledger of the consumer's "Do Not Sell or Share My Personal Information" (Cal. Civ. Code §1798.120) and "Limit the Use of My Sensitive Personal Information" (§1798.121) choices, for users and anonymous visitors; Global Privacy Control as a valid opt-out (CCPA Regulations §7025); the 12-month wait before asking to opt back in (§1798.135(c)(4)); an optional endpoint for the links and claiming a visitor's choices on login.

Rust port of [jeffersongoncalves/laravel-ccpa-opt-out](https://github.com/jeffersongoncalves/laravel-ccpa-opt-out).

> Laravel for Rust is in beta (0.x). This crate follows it and may break with it until 1.0.
>
> This crate gives you tooling. It does not make you compliant on its own.

## Installation

```toml
[dependencies]
laravel-rust-ccpa-opt-out = { git = "https://github.com/jeffersongoncalves/laravel-rust-ccpa-opt-out" }
```

```rust
use laravel_rust_ccpa_opt_out::{CcpaOptOutServiceProvider, HonorGlobalPrivacyControl};

providers.add(CcpaOptOutServiceProvider::<User>::new()); // migration (+ endpoint when CCPA_OPT_OUT_ROUTE is set)

route.get("/", home).middleware(HonorGlobalPrivacyControl::<User>::new());
```

| Env | Default | |
|---|---|---|
| `CCPA_OPT_OUT_STORE_REQUEST` | `true` | Keep IP address and user agent of endpoint and GPC records (§7101: 24 months) |
| `CCPA_OPT_OUT_HONOR_GPC` | `true` | `Sec-GPC: 1` opts out of sale and sharing (source `gpc`, recorded once) |
| `CCPA_OPT_OUT_REASK_AFTER` | `12 months` | Wait after an opt-out before asking to opt back in |
| `CCPA_OPT_OUT_ROUTE` | | Path of `POST {right, opted_out}`, such as `ccpa/opt-out`; unset = no endpoint |

Visitors are identified by a random id in the `ccpa_opt_out_id` cookie (set by the endpoint or the GPC middleware).

## Usage

```rust
use laravel_rust_ccpa_opt_out::{self as optout, ConsentSubject, Details, OptOutRight};

let ann = ConsentSubject::User(Subject::new("User", 1));
optout::opt_out(&ann, OptOutRight::SaleSharing, Details::default().source("settings")).await?;
optout::allows_sale_or_sharing(Some(&ann)).await?;     // false
optout::allows_sensitive_use(Some(&ann)).await?;       // true
optout::can_ask_to_opt_in(&ann, OptOutRight::SaleSharing).await?; // false for 12 months
optout::opt_in(&ann, OptOutRight::SaleSharing, Details::default()).await?;
optout::history(&ann, None).await?;

optout::sale_allowed::<User>(&request).await?;         // GPC header, user or cookie visitor: for ad pixels
optout::claim_visitor(&request, &user).await?;         // after login: copy the visitor's newer choices
```

```bash
curl -X POST /ccpa/opt-out -d '{"right": "limit_sensitive", "opted_out": true}'   # 201 {"right", "action"}
```

## Errors

Every function returns `laravel::Result`; the endpoint answers `422` to a bad body. Records are append-only: updating anything but `ip_address`/`user_agent`, or deleting, is an error. Differences from the PHP package: no `OptOutRecorded` event or Blade directive (call `sale_allowed`); claiming on login is your call to `claim_visitor`; the endpoint is enabled by setting its path.

## Testing

```bash
cargo test
```

On Windows, run the database tests in Docker (`rust:1`); SQLite paths on `D:\` trip the test database.

## License

The MIT License (MIT). See [LICENSE](LICENSE.md).
