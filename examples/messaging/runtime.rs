//! Messaging example runtime.

use omnia_wasi_http::{HttpDefault, WasiHttp};
use omnia_wasi_messaging::{MessagingDefault, WasiMessaging};
use omnia_wasi_otel::{OtelDefault, WasiOtel};

omnia::runtime!({
    hosts: {
        WasiHttp: HttpDefault,
        WasiMessaging: MessagingDefault,
        WasiOtel: OtelDefault,
    }
});
