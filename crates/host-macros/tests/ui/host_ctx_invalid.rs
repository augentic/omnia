use omnia_host_macros::HostCtx;

mod case_generic_host {
    use super::HostCtx;

    pub trait FooClient {}

    #[derive(HostCtx)]
    pub struct WasiFoo<T>(pub T);
}

mod case_missing_client {
    use super::HostCtx;

    #[derive(HostCtx)]
    pub struct WasiFoo;
}

fn main() {}
