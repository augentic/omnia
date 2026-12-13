//! Blobstore example runtime.

use omnia_wasi_blobstore::{BlobStoreDefault, WasiBlobStore};
use omnia_wasi_http::{HttpDefault, WasiHttp};
use omnia_wasi_otel::{OtelDefault, WasiOtel};

omnia::runtime!({
    hosts: {
        WasiHttp: HttpDefault,
        WasiOtel: OtelDefault,
        WasiBlobStore: BlobStoreDefault,
    }
});
