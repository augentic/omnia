//! The resource the host's telemetry carries, the runtime's own metrics under
//! a subscriber the process installed first, and the budget of the guest
//! metric totals.

use omnia_core::telemetry::Forwarded;
use omnia_core::{Telemetry, telemetry};
use opentelemetry::{Key, KeyValue, Value, global};
use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{self as common, AnyValue, any_value};
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value as Number;
use opentelemetry_proto::tonic::metrics::v1::{
    self as otlp, AggregationTemporality, NumberDataPoint, ResourceMetrics, Sum,
};
use opentelemetry_sdk::metrics::data::{AggregatedMetrics, Metric, MetricData, ScopeMetrics};
use opentelemetry_sdk::metrics::{InMemoryMetricExporter, SdkMeterProvider};
use prost::Message as _;
use tracing_subscriber::util::SubscriberInitExt;
use wasmtime::{
    Config, Engine, InstanceAllocationStrategy, PoolingAllocationConfig, PoolingAllocatorMetrics,
};

#[test]
fn resource_without_attributes() {
    check_resource(None, "resource-suite", env!("CARGO_PKG_VERSION"));
}

#[test]
fn resource_with_empty_version() {
    check_resource(Some("service.version="), "resource-suite", "");
}

#[test]
fn resource_with_empty_namespace() {
    check_resource(Some("service.namespace="), "", env!("CARGO_PKG_VERSION"));
}

fn check_resource(attributes: Option<&str>, namespace: &'static str, version: &'static str) {
    // SAFETY: nextest runs each test in a process of its own, and telemetry
    // starts only after the environment is written.
    #[expect(unsafe_code, reason = "resource detection reads the process environment")]
    unsafe {
        match attributes {
            Some(attributes) => std::env::set_var("OTEL_RESOURCE_ATTRIBUTES", attributes),
            None => std::env::remove_var("OTEL_RESOURCE_ATTRIBUTES"),
        }
    }
    Telemetry::new("resource-suite").build().expect("telemetry builds");
    let resource = telemetry::resource().expect("the resource publishes");
    assert_eq!(
        resource.get(&Key::from_static_str("service.namespace")),
        Some(Value::from(namespace))
    );
    assert_eq!(resource.get(&Key::from_static_str("service.version")), Some(Value::from(version)));
}

#[test]
fn installed_subscriber() {
    tracing_subscriber::registry().init();
    telemetry::count_message("early");

    let exporter = InMemoryMetricExporter::default();
    let provider = SdkMeterProvider::builder().with_periodic_exporter(exporter.clone()).build();
    global::set_meter_provider(provider.clone());
    Telemetry::new("installed-subscriber").build().expect("telemetry builds");

    let resource = telemetry::resource().expect("the resource publishes");
    assert_eq!(
        resource.get(&Key::from_static_str("service.name")),
        Some(Value::from("installed-subscriber"))
    );

    telemetry::record_pool(&idle_pool());
    telemetry::count_message("orders");
    telemetry::count_event("chat");
    telemetry::count_error("orders", Some("orders.created"));
    telemetry::count_error("chat", None);
    provider.force_flush().expect("the provider flushes");

    let finished = exporter.get_finished_metrics().expect("the exporter reads back");
    let latest = finished.last().expect("a recorded metric reached the provider");

    let scopes: Vec<_> = latest
        .scope_metrics()
        .map(|metrics| (metrics.scope().name(), metrics.scope().version()))
        .collect();
    assert_eq!(scopes, [("omnia", Some(env!("CARGO_PKG_VERSION")))]);

    let mut recorded: Vec<_> =
        latest.scope_metrics().flat_map(ScopeMetrics::metrics).flat_map(points).collect();
    recorded.sort();
    assert_eq!(
        recorded,
        [
            "counter event_counter{service=chat} 1",
            "counter message_counter{service=orders} 1",
            "counter processing_errors{service=chat} 1",
            "counter processing_errors{service=orders,topic=orders.created} 1",
            "gauge pool_component_instances{} 0",
            "gauge pool_core_instances{} 0",
            "gauge pool_memories{} 0",
            "gauge pool_stacks{} 0",
            "gauge pool_tables{} 0",
        ]
    );
}

// One guest export carries at most 4 MiB, so the totals' budget is reached
// through `forward_metrics` directly. Nothing answers the endpoint, and every
// point is a delta sum the totals take, so the queue holds nothing.
#[test]
fn guest_series_flood() {
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .expect("a loopback port");
    Telemetry::new("guest-series-flood")
        .endpoint(format!("http://{closed}"))
        .build()
        .expect("telemetry builds");

    let bytes = flood(0).encoded_len();
    assert!(bytes <= 4 << 20, "an export the queue takes");
    let refused = (0..(20 << 20) / bytes)
        .map(flood)
        .find(|export| telemetry::forward_metrics(export.clone()) == Forwarded::Full)
        .expect("the totals refuse before 20 MiB");

    assert_eq!(telemetry::forward_metrics(refused), Forwarded::Full);
    assert_eq!(telemetry::forward_metrics(flood(0)), Forwarded::Queued);
}

// Two delta counters of 1,800 series each, every one new to the totals.
fn flood(export: usize) -> ExportMetricsServiceRequest {
    let metric = |counter: usize| otlp::Metric {
        name: format!("flood-{export}-{counter}"),
        data: Some(Data::Sum(Sum {
            data_points: (0..1_800)
                .map(|series| NumberDataPoint {
                    attributes: vec![common::KeyValue {
                        key: "series".to_owned(),
                        value: Some(AnyValue {
                            value: Some(any_value::Value::StringValue(format!("{series:01000}"))),
                        }),
                        ..common::KeyValue::default()
                    }],
                    start_time_unix_nano: 1_000,
                    time_unix_nano: 2_000,
                    value: Some(Number::AsInt(1)),
                    ..NumberDataPoint::default()
                })
                .collect(),
            aggregation_temporality: AggregationTemporality::Delta as i32,
            is_monotonic: true,
        })),
        ..otlp::Metric::default()
    };
    ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            scope_metrics: vec![otlp::ScopeMetrics {
                metrics: vec![metric(0), metric(1)],
                ..otlp::ScopeMetrics::default()
            }],
            ..ResourceMetrics::default()
        }],
    }
}

fn idle_pool() -> PoolingAllocatorMetrics {
    let mut pool = PoolingAllocationConfig::new();
    pool.total_component_instances(1)
        .total_core_instances(1)
        .total_memories(1)
        .total_tables(1)
        .total_stacks(1);
    let mut config = Config::new();
    config.allocation_strategy(InstanceAllocationStrategy::Pooling(pool));
    let engine = Engine::new(&config).expect("pooling engine");
    engine.pooling_allocator_metrics().expect("the engine pools")
}

// each data point as `kind name{attributes} value`, attributes sorted
fn points(metric: &Metric) -> Vec<String> {
    let name = metric.name();
    match metric.data() {
        AggregatedMetrics::U64(MetricData::Gauge(gauge)) => gauge
            .data_points()
            .map(|point| line("gauge", name, point.attributes(), point.value()))
            .collect(),
        AggregatedMetrics::U64(MetricData::Sum(sum)) if sum.is_monotonic() => sum
            .data_points()
            .map(|point| line("counter", name, point.attributes(), point.value()))
            .collect(),
        _ => panic!("`{name}` is neither a u64 gauge nor a u64 counter"),
    }
}

fn line<'a>(
    kind: &str, name: &str, attributes: impl Iterator<Item = &'a KeyValue>, value: u64,
) -> String {
    let mut attributes: Vec<_> =
        attributes.map(|attribute| format!("{}={}", attribute.key, attribute.value)).collect();
    attributes.sort();
    format!("{kind} {name}{{{}}} {value}", attributes.join(","))
}
