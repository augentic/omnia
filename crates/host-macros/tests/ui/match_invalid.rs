mod case_match_arm_not_backend {
    omnia_host_macros::runtime!({
        hosts: {
            WasiHttp: match ready() {
                true => 1 + 2,
            },
        },
    });
}

mod case_match_empty_options {
    omnia_host_macros::runtime!({
        hosts: {
            WasiHttp: match ready() {
                true => Backend(),
            },
        },
    });
}

mod case_match_two_options {
    omnia_host_macros::runtime!({
        hosts: {
            WasiHttp: match ready() {
                true => Backend(one, two),
            },
        },
    });
}

mod case_match_no_arms {
    omnia_host_macros::runtime!({
        hosts: {
            WasiHttp: match ready() {},
        },
    });
}

mod case_match_inner_attr {
    omnia_host_macros::runtime!({
        hosts: {
            WasiHttp: match ready() {
                #![cfg(test)]
                true => Backend,
            },
        },
    });
}

fn main() {}
