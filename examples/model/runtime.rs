//! Model example runtime, with an example-local backend that serves a fixed
//! schema answer. See `README.md`.

cfg_select! {
    not(target_arch = "wasm32") => {
        use std::sync::Arc;

        use omnia_wasi_model::{
            Answer, FutureResult, Limits, ModelClient, Request, ToolHost, WasiModel,
        };
        use omnia_wasi_otel::{OtelDefault, WasiOtel};

        #[derive(Clone, Copy, Debug)]
        struct CannedVerdict;

        impl omnia::Connect for CannedVerdict {
            type ConnectOptions = omnia::NoOptions;

            fn connect_with(
                _options: omnia::NoOptions,
            ) -> impl std::future::Future<Output = anyhow::Result<Self>> {
                std::future::ready(Ok(Self))
            }
        }

        impl ModelClient for CannedVerdict {
            fn complete(
                &self, _request: Request, _tool_host: Arc<dyn ToolHost>,
            ) -> FutureResult<Answer> {
                let answer =
                    Answer::from(r#"{"verdict":"pass","reason":"the bounds check is correct"}"#);
                Box::pin(async move { Ok(answer) })
            }

            fn limits(&self) -> Limits {
                Limits::default()
            }
        }

        omnia::runtime!({
            mode: command,
            manifest: concat!(env!("CARGO_MANIFEST_DIR"), "/model/omnia.toml"),
            hosts: {
                WasiOtel: OtelDefault,
                WasiModel: CannedVerdict,
            }
        });
    }
    _ => {
        fn main() {}
    }
}
