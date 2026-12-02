# omnia-host-macros

Procedural macros for the host side of an Omnia runtime.

- **`runtime!`**, re-exported as `omnia::runtime!`, generates a deployment's backend bundle, host wiring, and entry point from a map of hosts to backends.
- **`#[derive(HostCtx)]`** generates the view a host crate's `Wasi<Service>` type assembles over its backend.
- **`#[derive(FromEnv)]`** generates the loaders that read a backend's options from environment variables.

The [`runtime!` reference](https://github.com/augentic/omnia/blob/main/docs/reference/runtime-macro.md) lists every key and generated item. The [CLI reference](https://github.com/augentic/omnia/blob/main/docs/reference/cli.md) gives the generated `main`'s grammar. [Architecture](https://github.com/augentic/omnia/blob/main/docs/Architecture.md#extending-omnia) shows how a host and its bundle meet. The derives are documented on their items.

## License

MIT OR Apache-2.0
