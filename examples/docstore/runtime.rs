//! DocStore example runtime.

use omnia_wasi_docstore::{DocStoreDefault, WasiDocStore};
use omnia_wasi_http::{HttpDefault, WasiHttp};
use omnia_wasi_otel::{OtelDefault, WasiOtel};

omnia::runtime!({
    hosts: {
        WasiHttp: HttpDefault,
        WasiOtel: OtelDefault,
        WasiDocStore: DocStoreDefault,
    }
});
