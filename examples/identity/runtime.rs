//! Identity example runtime.

use omnia_wasi_http::{HttpDefault, WasiHttp};
use omnia_wasi_identity::{IdentityDefault, WasiIdentity};
use omnia_wasi_otel::{OtelDefault, WasiOtel};

omnia::runtime!({
    hosts: {
        WasiHttp: HttpDefault,
        WasiOtel: OtelDefault,
        WasiIdentity: IdentityDefault,
    }
});
