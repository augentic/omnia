//! Vault example runtime.

use omnia_wasi_http::{HttpDefault, WasiHttp};
use omnia_wasi_otel::{OtelDefault, WasiOtel};
use omnia_wasi_vault::{VaultDefault, WasiVault};

omnia::runtime!({
    hosts: {
        WasiHttp: HttpDefault,
        WasiOtel: OtelDefault,
        WasiVault: VaultDefault,
    }
});
