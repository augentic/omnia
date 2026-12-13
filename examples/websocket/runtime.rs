//! WebSocket example runtime.

use omnia_wasi_otel::{OtelDefault, WasiOtel};
use omnia_wasi_websocket::{WasiWebSocket, WebSocketDefault};

omnia::runtime!({
    hosts: {
        WasiOtel: OtelDefault,
        WasiWebSocket: WebSocketDefault,
    }
});
