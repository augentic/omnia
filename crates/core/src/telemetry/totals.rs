//! The running totals the host keeps of guest counters and histograms, so
//! each of their series reaches the collector from one writer.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::mem;

use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
use opentelemetry_proto::tonic::metrics::v1::metric::Data;
use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value as Number;
use opentelemetry_proto::tonic::metrics::v1::{
    AggregationTemporality, Histogram, HistogramDataPoint, Metric, NumberDataPoint,
    ResourceMetrics, ScopeMetrics, Sum,
};
use opentelemetry_sdk::metrics::Temporality;
use prost::Message;

// The attribute sets one metric holds before the rest fold into its overflow
// series, the limit and attribute `opentelemetry_sdk` holds its own to.
const SERIES_LIMIT: usize = 2_000;
const OVERFLOW: &str = "otel.metric.overflow";

// The bytes the totals may hold. Past it, an export that would start a series
// is refused.
const TOTALS_BYTES: usize = 16 << 20;

// what a series and a metric hold beyond their keys, as the budget counts them
const SERIES_BYTES: usize = 96;
const METRIC_BYTES: usize = 256;

// the encoding a nested message adds to its content: a tag and a length
const NESTING_BYTES: usize = 16;

// Every series of guest counters and histograms, by the metric it belongs to.
pub(super) struct Totals {
    delta: bool,
    metrics: BTreeMap<MetricKey, Instrument>,
    held: usize,
    overflow: Vec<u8>,
}

impl Totals {
    // sent in `temporality`, as the host's own metrics are; a variant the SDK
    // adds later is sent cumulative
    pub(super) fn new(temporality: Temporality) -> Self {
        Self {
            delta: matches!(temporality, Temporality::Delta | Temporality::LowMemory),
            metrics: BTreeMap::new(),
            held: 0,
            overflow: attributes_key(&mut overflow_attributes()),
        }
    }

    // Adds all of `folds`, or none and false when they would start a series
    // past the budget.
    #[must_use]
    pub(super) fn add(&mut self, folds: Folds) -> bool {
        let cost = self.cost(&folds);
        if cost > 0 && self.held.saturating_add(cost) > TOTALS_BYTES {
            return false;
        }
        for fold in folds.0 {
            self.fold(fold);
        }
        true
    }

    // the bytes `folds` would add, deciding each new series as `fold` does
    fn cost(&self, folds: &Folds) -> usize {
        let mut pending: HashMap<&MetricKey, Fresh<'_>> = HashMap::new();
        let mut bytes = 0;
        for fold in &folds.0 {
            let held = self.metrics.get(&fold.key);
            let fresh = pending.entry(&fold.key).or_insert_with(|| {
                if held.is_none() {
                    bytes += fold.header.bytes(&fold.key);
                }
                Fresh::default()
            });
            for (key, series) in &fold.points {
                if held.is_some_and(|metric| metric.series.contains_key(key))
                    || !fresh.keys.insert(key.as_slice())
                {
                    continue;
                }
                let labelled = held.map_or(0, |metric| metric.labelled(&self.overflow));
                if labelled + fresh.labelled < SERIES_LIMIT {
                    fresh.labelled += 1;
                    bytes += series.bytes(key);
                } else if !fresh.overflow
                    && !held.is_some_and(|metric| metric.series.contains_key(&self.overflow))
                {
                    fresh.overflow = true;
                    bytes += series.bytes(&self.overflow);
                }
            }
        }
        bytes
    }

    fn fold(&mut self, fold: Fold) {
        let metric = match self.metrics.entry(fold.key) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                self.held += fold.header.bytes(entry.key());
                entry.insert(Instrument {
                    header: fold.header,
                    series: BTreeMap::new(),
                })
            }
        };
        for (key, mut report) in fold.points {
            let key = if metric.series.contains_key(&key)
                || metric.labelled(&self.overflow) < SERIES_LIMIT
            {
                key
            } else {
                report.attributes = overflow_attributes();
                self.overflow.clone()
            };
            match metric.series.entry(key) {
                Entry::Occupied(mut entry) => {
                    let before = entry.get().bytes(entry.key());
                    entry.get_mut().add(report);
                    let after = entry.get().bytes(entry.key());
                    self.held = (self.held + after).saturating_sub(before);
                }
                Entry::Vacant(entry) => {
                    self.held += report.bytes(entry.key());
                    entry.insert(report);
                }
            }
        }
    }

    // The totals as exports of at most `export_bytes` each, stamped `now`.
    // Each run of one metric's points that fits an export goes under a
    // resource entry of its own.
    //
    // A cumulative send carries every series. A delta send carries the series
    // that changed, and each starts again from zero at `now`.
    pub(super) fn snapshot(
        &mut self, now: u64, export_bytes: usize,
    ) -> Vec<ExportMetricsServiceRequest> {
        let mut exports = Vec::new();
        let mut export = ExportMetricsServiceRequest::default();
        let mut bytes = 0;
        for (key, metric) in &mut self.metrics {
            let cumulative = !self.delta || key.kind == (Kind::Sum { monotonic: false });
            let entry_bytes = metric.header.entry_bytes(key);
            let mut run: Option<Data> = None;
            let points =
                metric.series.values_mut().filter_map(|series| series.collect(now, cumulative));
            for point in points {
                let point_bytes = point.encoded_len() + NESTING_BYTES;
                let opening = if run.is_some() { 0 } else { entry_bytes };
                if bytes > 0 && bytes + opening + point_bytes > export_bytes {
                    export
                        .resource_metrics
                        .extend(run.take().map(|data| metric.header.entry(key, data)));
                    exports.push(mem::take(&mut export));
                    bytes = 0;
                }
                if run.is_none() {
                    bytes += entry_bytes;
                }
                bytes += point_bytes;
                point.push_into(run.get_or_insert_with(|| key.kind.data(cumulative)));
            }
            export.resource_metrics.extend(run.map(|data| metric.header.entry(key, data)));
        }
        if !export.resource_metrics.is_empty() {
            exports.push(export);
        }
        exports
    }
}

#[derive(Default)]
struct Fresh<'a> {
    keys: HashSet<&'a [u8]>,
    labelled: usize,
    overflow: bool,
}

fn overflow_attributes() -> Vec<KeyValue> {
    vec![KeyValue {
        key: OVERFLOW.to_owned(),
        value: Some(AnyValue {
            value: Some(any_value::Value::BoolValue(true)),
        }),
        ..KeyValue::default()
    }]
}

// The attributes, sorted by key so their order never splits a series, and
// encoded as the series' key.
fn attributes_key(attributes: &mut [KeyValue]) -> Vec<u8> {
    attributes.sort_by(|a, b| a.key.cmp(&b.key));
    let mut key = Vec::new();
    for attribute in attributes.iter() {
        attribute.encode_length_delimited(&mut key).expect("a `Vec` grows to fit");
    }
    key
}

// One metric's identity: its resource and scope, encoded, its name and unit,
// and its kind.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct MetricKey {
    resource: Vec<u8>,
    scope: Vec<u8>,
    name: String,
    unit: String,
    kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Kind {
    Sum { monotonic: bool },
    Histogram,
}

// the resource and scope a metric is sent under, with no children, and its description
#[derive(Clone)]
struct Header {
    resource: ResourceMetrics,
    scope: ScopeMetrics,
    description: String,
}

impl Header {
    const fn bytes(&self, key: &MetricKey) -> usize {
        2 * (key.resource.len() + key.scope.len() + key.name.len() + key.unit.len())
            + self.description.len()
            + METRIC_BYTES
    }

    // what the metric's `entry` counts against an export's limit before its points
    fn entry_bytes(&self, key: &MetricKey) -> usize {
        self.resource.encoded_len()
            + self.scope.encoded_len()
            + key.name.len()
            + key.unit.len()
            + self.description.len()
            + 4 * NESTING_BYTES
    }

    // the metric's resource and scope entries, holding `data` alone
    fn entry(&self, key: &MetricKey, data: Data) -> ResourceMetrics {
        let metric = Metric {
            name: key.name.clone(),
            description: self.description.clone(),
            unit: key.unit.clone(),
            data: Some(data),
            ..Metric::default()
        };
        ResourceMetrics {
            scope_metrics: vec![ScopeMetrics {
                metrics: vec![metric],
                ..self.scope.clone()
            }],
            ..self.resource.clone()
        }
    }
}

struct Instrument {
    header: Header,
    series: BTreeMap<Vec<u8>, Series>,
}

impl Instrument {
    // the series apart from the overflow one
    fn labelled(&self, overflow: &[u8]) -> usize {
        self.series.len() - usize::from(self.series.contains_key(overflow))
    }
}

// One series' total. Under delta, `start` is where its next send begins.
struct Series {
    attributes: Vec<KeyValue>,
    start: u64,
    time: u64,
    value: Value,
    changed: bool,
}

impl Series {
    fn number(mut point: NumberDataPoint, value: Value) -> (Vec<u8>, Self) {
        let key = attributes_key(&mut point.attributes);
        (key, Self::new(point.attributes, point.start_time_unix_nano, point.time_unix_nano, value))
    }

    fn histogram(mut point: HistogramDataPoint) -> (Vec<u8>, Self) {
        let value = Value::Histogram(Buckets {
            count: point.count,
            sum: point.sum,
            bounds: point.explicit_bounds,
            counts: point.bucket_counts,
            min: point.min,
            max: point.max,
        });
        let key = attributes_key(&mut point.attributes);
        (key, Self::new(point.attributes, point.start_time_unix_nano, point.time_unix_nano, value))
    }

    const fn new(attributes: Vec<KeyValue>, start: u64, time: u64, value: Value) -> Self {
        Self {
            attributes,
            start,
            time,
            value,
            changed: true,
        }
    }

    // a report of another type, or a histogram's of other bounds, starts the series again
    fn add(&mut self, report: Self) {
        if self.value.add(&report.value) {
            self.time = self.time.max(report.time);
            self.changed = true;
        } else {
            *self = report;
        }
    }

    const fn bytes(&self, key: &[u8]) -> usize {
        2 * key.len() + SERIES_BYTES + self.value.bytes()
    }

    fn collect(&mut self, now: u64, cumulative: bool) -> Option<DataPoint> {
        if !cumulative && !self.changed {
            return None;
        }
        let time = now.max(self.time);
        let point = self.value.point(self.attributes.clone(), self.start, time);
        self.changed = false;
        if !cumulative {
            self.start = time;
            self.time = time;
            self.value = self.value.zeroed();
        }
        Some(point)
    }
}

#[derive(Clone)]
enum Value {
    Int(i64),
    Double(f64),
    Histogram(Buckets),
}

#[derive(Clone)]
struct Buckets {
    count: u64,
    sum: Option<f64>,
    bounds: Vec<f64>,
    counts: Vec<u64>,
    min: Option<f64>,
    max: Option<f64>,
}

impl Value {
    const fn number(value: Option<Number>) -> Option<Self> {
        match value {
            Some(Number::AsInt(value)) => Some(Self::Int(value)),
            Some(Number::AsDouble(value)) => Some(Self::Double(value)),
            None => None,
        }
    }

    // false, and nothing added, when `other` can't be added to this
    fn add(&mut self, other: &Self) -> bool {
        match (self, other) {
            (Self::Int(total), Self::Int(value)) => *total = total.saturating_add(*value),
            (Self::Double(total), Self::Double(value)) => *total += value,
            (Self::Histogram(total), Self::Histogram(value)) if total.bounds == value.bounds => {
                total.count = total.count.saturating_add(value.count);
                total.sum = total.sum.zip(value.sum).map(|(total, value)| total + value);
                for (total, value) in total.counts.iter_mut().zip(&value.counts) {
                    *total = total.saturating_add(*value);
                }
                total.min = extreme(total.min, value.min, f64::min);
                total.max = extreme(total.max, value.max, f64::max);
            }
            _ => return false,
        }
        true
    }

    fn zeroed(&self) -> Self {
        match self {
            Self::Int(_) => Self::Int(0),
            Self::Double(_) => Self::Double(0.0),
            Self::Histogram(buckets) => Self::Histogram(Buckets {
                count: 0,
                sum: Some(0.0),
                bounds: buckets.bounds.clone(),
                counts: vec![0; buckets.counts.len()],
                min: None,
                max: None,
            }),
        }
    }

    const fn bytes(&self) -> usize {
        match self {
            Self::Int(_) | Self::Double(_) => 0,
            Self::Histogram(buckets) => 8 * (buckets.bounds.len() + buckets.counts.len()),
        }
    }

    fn point(&self, attributes: Vec<KeyValue>, start: u64, time: u64) -> DataPoint {
        let value = match self {
            Self::Int(value) => Number::AsInt(*value),
            Self::Double(value) => Number::AsDouble(*value),
            Self::Histogram(buckets) => {
                return DataPoint::Histogram(HistogramDataPoint {
                    attributes,
                    start_time_unix_nano: start,
                    time_unix_nano: time,
                    count: buckets.count,
                    sum: buckets.sum,
                    bucket_counts: buckets.counts.clone(),
                    explicit_bounds: buckets.bounds.clone(),
                    min: buckets.min,
                    max: buckets.max,
                    ..HistogramDataPoint::default()
                });
            }
        };
        DataPoint::Number(NumberDataPoint {
            attributes,
            start_time_unix_nano: start,
            time_unix_nano: time,
            value: Some(value),
            ..NumberDataPoint::default()
        })
    }
}

fn extreme(a: Option<f64>, b: Option<f64>, pick: fn(f64, f64) -> f64) -> Option<f64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(pick(a, b)),
        (a, b) => a.or(b),
    }
}

enum DataPoint {
    Number(NumberDataPoint),
    Histogram(HistogramDataPoint),
}

impl DataPoint {
    fn encoded_len(&self) -> usize {
        match self {
            Self::Number(point) => point.encoded_len(),
            Self::Histogram(point) => point.encoded_len(),
        }
    }

    fn push_into(self, data: &mut Data) {
        match (data, self) {
            (Data::Sum(sum), Self::Number(point)) => sum.data_points.push(point),
            (Data::Histogram(histogram), Self::Histogram(point)) => {
                histogram.data_points.push(point);
            }
            _ => unreachable!("a metric's kind decides its points"),
        }
    }
}

// The points of an export the totals add: those of its delta sums and of its
// delta histograms with explicit bounds, by metric.
pub(super) struct Folds(Vec<Fold>);

struct Fold {
    key: MetricKey,
    header: Header,
    points: Points,
}

// each point's series, by its encoded attributes
type Points = Vec<(Vec<u8>, Series)>;

impl Folds {
    // Takes the points the totals add out of `export`, leaving the rest. A
    // metric, scope, or resource left with nothing is dropped.
    pub(super) fn take(export: &mut ExportMetricsServiceRequest) -> Self {
        let mut folds = Vec::new();
        export.resource_metrics.retain_mut(|resource| {
            let header = ResourceMetrics {
                resource: resource.resource.clone(),
                scope_metrics: Vec::new(),
                schema_url: resource.schema_url.clone(),
            };
            let resource_key = header.encode_to_vec();
            let had = !resource.scope_metrics.is_empty();
            resource.scope_metrics.retain_mut(|scope| {
                let scope_header = ScopeMetrics {
                    scope: scope.scope.clone(),
                    metrics: Vec::new(),
                    schema_url: scope.schema_url.clone(),
                };
                let scope_key = scope_header.encode_to_vec();
                let had = !scope.metrics.is_empty();
                scope.metrics.retain_mut(|metric| {
                    let Some((kind, points, emptied)) = take_points(metric) else {
                        return true;
                    };
                    if !points.is_empty() {
                        folds.push(Fold {
                            key: MetricKey {
                                resource: resource_key.clone(),
                                scope: scope_key.clone(),
                                name: metric.name.clone(),
                                unit: metric.unit.clone(),
                                kind,
                            },
                            header: Header {
                                resource: header.clone(),
                                scope: scope_header.clone(),
                                description: metric.description.clone(),
                            },
                            points,
                        });
                    }
                    !emptied
                });
                !had || !scope.metrics.is_empty()
            });
            !had || !resource.scope_metrics.is_empty()
        });
        Self(folds)
    }

    pub(super) const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

// the points the totals add, and whether the metric is left with none; a
// malformed point stays behind
fn take_points(metric: &mut Metric) -> Option<(Kind, Points, bool)> {
    let delta = AggregationTemporality::Delta as i32;
    let mut taken = Vec::new();
    match metric.data.as_mut()? {
        Data::Sum(sum) if sum.aggregation_temporality == delta && !sum.data_points.is_empty() => {
            for point in mem::take(&mut sum.data_points) {
                match Value::number(point.value) {
                    Some(value) => taken.push(Series::number(point, value)),
                    None => sum.data_points.push(point),
                }
            }
            Some((
                Kind::Sum {
                    monotonic: sum.is_monotonic,
                },
                taken,
                sum.data_points.is_empty(),
            ))
        }
        Data::Histogram(histogram)
            if histogram.aggregation_temporality == delta && !histogram.data_points.is_empty() =>
        {
            for point in mem::take(&mut histogram.data_points) {
                if point.bucket_counts.len() == point.explicit_bounds.len() + 1 {
                    taken.push(Series::histogram(point));
                } else {
                    histogram.data_points.push(point);
                }
            }
            Some((Kind::Histogram, taken, histogram.data_points.is_empty()))
        }
        _ => None,
    }
}

impl Kind {
    const fn data(self, cumulative: bool) -> Data {
        let temporality = if cumulative {
            AggregationTemporality::Cumulative as i32
        } else {
            AggregationTemporality::Delta as i32
        };
        match self {
            Self::Sum { monotonic } => Data::Sum(Sum {
                data_points: Vec::new(),
                aggregation_temporality: temporality,
                is_monotonic: monotonic,
            }),
            Self::Histogram => Data::Histogram(Histogram {
                data_points: Vec::new(),
                aggregation_temporality: temporality,
            }),
        }
    }
}

// the split of the totals across exports, which no guest reaches in a test's
// time: one export carries 4 MiB
#[cfg(test)]
mod tests {
    mod snapshot {
        use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
        use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
        use opentelemetry_proto::tonic::metrics::v1::metric::Data;
        use opentelemetry_proto::tonic::metrics::v1::number_data_point::Value as Number;
        use opentelemetry_proto::tonic::metrics::v1::{
            AggregationTemporality, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum,
        };
        use opentelemetry_sdk::metrics::Temporality;
        use prost::Message;

        use super::super::{Folds, Totals};

        // `orders` outgrows one export, and `refunds` starts in the export `orders` ends in
        #[test]
        fn several_exports() {
            const LIMIT: usize = 400;

            let mut totals = Totals::new(Temporality::Cumulative);
            let mut export = ExportMetricsServiceRequest {
                resource_metrics: vec![ResourceMetrics {
                    scope_metrics: vec![ScopeMetrics {
                        metrics: vec![counter("orders", 42), counter("refunds", 1)],
                        ..ScopeMetrics::default()
                    }],
                    ..ResourceMetrics::default()
                }],
            };
            assert!(totals.add(Folds::take(&mut export)));

            let exports = totals.snapshot(5, LIMIT);
            assert!(exports.len() > 1, "one export");
            assert!(exports.iter().all(|export| export.encoded_len() <= LIMIT));

            let sent: Vec<(&str, i64)> = exports
                .iter()
                .flat_map(|export| &export.resource_metrics)
                .flat_map(entry)
                .collect();
            let orders = (0..42).map(|series| ("orders", series));
            assert_eq!(sent, orders.chain([("refunds", 0)]).collect::<Vec<_>>());

            let last = exports.last().expect("an export");
            let names: Vec<_> =
                last.resource_metrics.iter().map(|resource| entry(resource)[0].0).collect();
            assert_eq!(names, ["orders", "refunds"]);
        }

        // a delta counter of `points` series, each counting its own index
        fn counter(name: &str, points: i64) -> Metric {
            let point = |series: i64| NumberDataPoint {
                attributes: vec![KeyValue {
                    key: "series".to_owned(),
                    value: Some(AnyValue {
                        value: Some(any_value::Value::StringValue(format!("{series:04}"))),
                    }),
                    ..KeyValue::default()
                }],
                start_time_unix_nano: 1,
                time_unix_nano: 2,
                value: Some(Number::AsInt(series)),
                ..NumberDataPoint::default()
            };
            Metric {
                name: name.to_owned(),
                data: Some(Data::Sum(Sum {
                    data_points: (0..points).map(point).collect(),
                    aggregation_temporality: AggregationTemporality::Delta as i32,
                    is_monotonic: true,
                })),
                ..Metric::default()
            }
        }

        // the name and value of each point of a resource entry's one metric
        fn entry(resource: &ResourceMetrics) -> Vec<(&str, i64)> {
            let [scope] = resource.scope_metrics.as_slice() else {
                panic!("one scope, got {}", resource.scope_metrics.len());
            };
            let [metric] = scope.metrics.as_slice() else {
                panic!("one metric, got {}", scope.metrics.len());
            };
            let Some(Data::Sum(sum)) = &metric.data else {
                panic!("`{}` is a sum", metric.name);
            };
            sum.data_points
                .iter()
                .map(|point| match point.value {
                    Some(Number::AsInt(value)) => (metric.name.as_str(), value),
                    _ => panic!("`{}` counts in integers", metric.name),
                })
                .collect()
        }
    }
}
