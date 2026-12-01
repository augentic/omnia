//! # Aggregate
//!
//! The accumulators behind the guest's synchronous instruments: what each
//! records per attribute set and the `omnia:otel` metric data one collection
//! yields. `meter` wraps them in the `opentelemetry` instrument handles.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::time::SystemTime;

use opentelemetry::KeyValue;

use crate::otel::convert::unix_nanos;
use crate::otel::metrics as wasi;

pub const DEFAULT_BOUNDARIES: [f64; 15] = [
    0.0, 5.0, 10.0, 25.0, 50.0, 75.0, 100.0, 250.0, 500.0, 750.0, 1000.0, 2500.0, 5000.0, 7500.0,
    10000.0,
];

pub trait Measurement:
    Copy + Default + PartialOrd + Into<wasi::Number> + fmt::Debug + Send + Sync + 'static
{
    // integers saturate, so adding never panics
    fn add(self, other: Self) -> Self;

    fn as_f64(self) -> f64;
}

impl Measurement for u64 {
    fn add(self, other: Self) -> Self {
        self.saturating_add(other)
    }

    #[expect(clippy::cast_precision_loss, reason = "the boundary scale is `f64` by contract")]
    fn as_f64(self) -> f64 {
        self as f64
    }
}

impl Measurement for i64 {
    fn add(self, other: Self) -> Self {
        self.saturating_add(other)
    }

    #[expect(clippy::cast_precision_loss, reason = "the boundary scale is `f64` by contract")]
    fn as_f64(self) -> f64 {
        self as f64
    }
}

impl Measurement for f64 {
    fn add(self, other: Self) -> Self {
        self + other
    }

    fn as_f64(self) -> f64 {
        self
    }
}

// an attribute set as a time-series key: sorted by key, the last value
// winning for a duplicated key
type Attributes = Vec<KeyValue>;

pub trait Aggregate: fmt::Debug + Send + Sync + 'static {
    type Value: Measurement;

    fn record(&mut self, value: Self::Value, attributes: &[KeyValue]);

    // `None` when nothing was recorded, and a delta aggregation starts over
    fn collect(&mut self, now: SystemTime) -> Option<wasi::MetricData>;
}

// a counter or an up-down counter
#[derive(Debug)]
pub struct Sum<T> {
    totals: HashMap<Attributes, T>,
    start_time: SystemTime,
    monotonic: bool,
    delta: bool,
}

impl<T> Sum<T> {
    pub fn new(monotonic: bool, delta: bool, now: SystemTime) -> Self {
        Self {
            totals: HashMap::new(),
            start_time: now,
            monotonic,
            delta,
        }
    }
}

impl<T: Measurement> Aggregate for Sum<T> {
    type Value = T;

    fn record(&mut self, value: T, attributes: &[KeyValue]) {
        // a negative increment on a monotonic counter is dropped, as in the sdk
        if self.monotonic && value < T::default() {
            return;
        }
        let total = self.totals.entry(attribute_set(attributes)).or_default();
        *total = total.add(value);
    }

    fn collect(&mut self, now: SystemTime) -> Option<wasi::MetricData> {
        if self.totals.is_empty() {
            return None;
        }
        let (points, start_time): (Vec<_>, _) = if self.delta {
            let points = std::mem::take(&mut self.totals).into_iter().collect();
            (points, std::mem::replace(&mut self.start_time, now))
        } else {
            let points = self.totals.iter().map(|(attrs, total)| (attrs.clone(), *total)).collect();
            (points, self.start_time)
        };
        let (start, time) = (unix_nanos(start_time), unix_nanos(now));
        Some(wasi::MetricData::Sum(wasi::Sum {
            data_points: points
                .into_iter()
                .map(|(attributes, value)| number_point(attributes, value, start, time))
                .collect(),
            aggregation_temporality: if self.delta {
                wasi::AggregationTemporality::Delta
            } else {
                wasi::AggregationTemporality::Cumulative
            },
            is_monotonic: self.monotonic,
        }))
    }
}

fn attribute_set(attributes: &[KeyValue]) -> Attributes {
    attributes
        .iter()
        .map(|kv| (kv.key.clone(), kv.value.clone()))
        .collect::<BTreeMap<_, _>>()
        .into_iter()
        .map(|(key, value)| KeyValue::new(key, value))
        .collect()
}

fn number_point(
    attributes: Attributes, value: impl Into<wasi::Number>, start: u64, time: u64,
) -> wasi::NumberDataPoint {
    wasi::NumberDataPoint {
        attributes: convert(attributes),
        start_time_unix_nano: Some(start),
        time_unix_nano: time,
        value: value.into(),
        exemplars: Vec::new(),
    }
}

fn convert(attributes: Attributes) -> Vec<wasi::KeyValue> {
    attributes.into_iter().map(Into::into).collect()
}

// a gauge
#[derive(Debug)]
pub struct LastValue<T> {
    values: HashMap<Attributes, T>,
    start_time: SystemTime,
}

impl<T> LastValue<T> {
    pub fn new(now: SystemTime) -> Self {
        Self {
            values: HashMap::new(),
            start_time: now,
        }
    }
}

impl<T: Measurement> Aggregate for LastValue<T> {
    type Value = T;

    fn record(&mut self, value: T, attributes: &[KeyValue]) {
        self.values.insert(attribute_set(attributes), value);
    }

    // A gauge reports only the series recorded since the last collection, as
    // the SDK's delta gauge does.
    fn collect(&mut self, now: SystemTime) -> Option<wasi::MetricData> {
        if self.values.is_empty() {
            return None;
        }
        let start = unix_nanos(std::mem::replace(&mut self.start_time, now));
        let time = unix_nanos(now);
        Some(wasi::MetricData::Gauge(wasi::Gauge {
            data_points: std::mem::take(&mut self.values)
                .into_iter()
                .map(|(attributes, value)| number_point(attributes, value, start, time))
                .collect(),
        }))
    }
}

#[derive(Debug)]
pub struct Histogram<T> {
    bounds: Vec<f64>,
    buckets: HashMap<Attributes, Buckets<T>>,
    start_time: SystemTime,
}

impl<T> Histogram<T> {
    // `bounds` pass `valid_boundaries`
    pub fn new(bounds: Vec<f64>, now: SystemTime) -> Self {
        Self {
            bounds,
            buckets: HashMap::new(),
            start_time: now,
        }
    }
}

impl<T: Measurement> Aggregate for Histogram<T> {
    type Value = T;

    fn record(&mut self, value: T, attributes: &[KeyValue]) {
        // bucket `i` holds `(bounds[i - 1], bounds[i]]`; the last is open-ended
        let index = self.bounds.partition_point(|bound| *bound < value.as_f64());
        let buckets = self.buckets.entry(attribute_set(attributes)).or_insert_with(|| Buckets {
            counts: vec![0; self.bounds.len() + 1],
            count: 0,
            sum: T::default(),
            min: value,
            max: value,
        });
        buckets.counts[index] += 1;
        buckets.count += 1;
        buckets.sum = buckets.sum.add(value);
        if value < buckets.min {
            buckets.min = value;
        }
        if value > buckets.max {
            buckets.max = value;
        }
    }

    fn collect(&mut self, now: SystemTime) -> Option<wasi::MetricData> {
        if self.buckets.is_empty() {
            return None;
        }
        let start = unix_nanos(std::mem::replace(&mut self.start_time, now));
        let time = unix_nanos(now);
        Some(wasi::MetricData::Histogram(wasi::Histogram {
            data_points: std::mem::take(&mut self.buckets)
                .into_iter()
                .map(|(attributes, buckets)| wasi::HistogramDataPoint {
                    attributes: convert(attributes),
                    start_time_unix_nano: Some(start),
                    time_unix_nano: time,
                    count: buckets.count,
                    sum: Some(buckets.sum.as_f64()),
                    bucket_counts: buckets.counts,
                    explicit_bounds: self.bounds.clone(),
                    exemplars: Vec::new(),
                    min: Some(buckets.min.as_f64()),
                    max: Some(buckets.max.as_f64()),
                })
                .collect(),
            aggregation_temporality: wasi::AggregationTemporality::Delta,
        }))
    }
}

#[derive(Debug)]
struct Buckets<T> {
    // one more entry than the bounds, the last bucket open-ended
    counts: Vec<u64>,
    count: u64,
    sum: T,
    min: T,
    max: T,
}

pub fn valid_boundaries(bounds: &[f64]) -> bool {
    bounds.iter().all(|bound| bound.is_finite()) && bounds.is_sorted_by(|a, b| a < b)
}
