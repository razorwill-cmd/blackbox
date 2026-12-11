//! Lightweight SVG and HTML charts. Each chart states its data in text for
//! screen readers and shows exact values on hover through native tooltips.
use leptos::prelude::*;

use crate::{
    analytics::Bin,
    app::{count, date_time, dollars, time},
};

/// A bucket boundary: the time of day, or the date too once a series spans
/// a day or more.
fn when(bins: &[Bin], ms: i64) -> String {
    let span = match (bins.first(), bins.last()) {
        (Some(a), Some(b)) => b.end_ms - a.start_ms,
        _ => 0,
    };
    if span >= 86_400_000 {
        date_time(ms)
    } else {
        time(ms)
    }
}

/// One stacked series of a bar chart.
#[derive(Clone, Copy)]
pub struct Series {
    pub label: &'static str,
    /// CSS class that sets the series color, such as `series-1`.
    pub class: &'static str,
    pub value: fn(&Bin) -> u64,
}

const WIDTH: f64 = 600.0;
const HEIGHT: f64 = 140.0;

/// Stacked bars over time buckets.
#[component]
pub fn StackedBars(
    bins: Signal<Vec<Bin>>,
    series: &'static [Series],
    /// What one unit is, for the accessible summary ("events", "tokens").
    unit: &'static str,
    #[prop(into)] empty: String,
) -> impl IntoView {
    let data = Memo::new(move |_| bins.get());
    let summary = move || {
        data.with(|bins| {
            let totals: Vec<String> = series
                .iter()
                .map(|s| {
                    format!(
                        "{} {}",
                        count(bins.iter().map(s.value).sum()),
                        s.label.to_lowercase()
                    )
                })
                .collect();
            match (bins.first(), bins.last()) {
                (Some(a), Some(b)) => format!(
                    "{} {unit} between {} and {} {zone}: {}",
                    count(
                        bins.iter()
                            .map(|b| series.iter().map(|s| (s.value)(b)).sum::<u64>())
                            .sum()
                    ),
                    when(bins, a.start_ms),
                    when(bins, b.end_ms),
                    totals.join(", "),
                    zone = crate::format::zone(),
                ),
                _ => format!("No {unit}"),
            }
        })
    };
    view! {
        <figure class="chart">
            {move || {
                let bins = data.get();
                let max = bins.iter().map(|b| series.iter().map(|s| (s.value)(b)).sum::<u64>()).max().unwrap_or(0);
                if max == 0 {
                    return view!{<div class="chart-empty">{empty.clone()}</div>}.into_any();
                }
                let slot = WIDTH / bins.len() as f64;
                let gap = (slot * 0.18).min(6.0);
                let bars = bins.iter().enumerate().map(|(i, bin)| {
                    let x = i as f64 * slot + gap / 2.0;
                    let mut y = HEIGHT;
                    let parts = series.iter().map(|s| {
                        let v = (s.value)(bin);
                        let h = v as f64 / max as f64 * (HEIGHT - 4.0);
                        y -= h;
                        (v > 0).then(|| view!{<rect class=s.class x=x y=y width=(slot - gap).max(1.0) height=h>
                            <title>{format!("{} {} · {}–{} {}", count(v), s.label.to_lowercase(), when(&bins, bin.start_ms), when(&bins, bin.end_ms), crate::format::zone())}</title></rect>})
                    }).collect_view();
                    view!{<g>{parts}</g>}
                }).collect_view();
                let first = bins.first().map(|b| when(&bins, b.start_ms)).unwrap_or_default();
                let last = bins.last().map(|b| when(&bins, b.end_ms)).unwrap_or_default();
                view!{
                    <div class="chart-plot">
                        <span class="chart-max">{count(max)}</span>
                        <svg viewBox=format!("0 0 {WIDTH} {HEIGHT}") preserveAspectRatio="none" aria-hidden="true">
                            <line class="chart-axis" x1="0" y1=HEIGHT x2=WIDTH y2=HEIGHT/>
                            <line class="chart-guide" x1="0" y1="4" x2=WIDTH y2="4"/>
                            {bars}
                        </svg>
                    </div>
                    <div class="chart-range"><time>{first}</time><time>{format!("{last} {}", crate::format::zone())}</time></div>
                }.into_any()
            }}
            <figcaption class="chart-legend">
                {series.iter().map(|s| view!{<span><i class=s.class aria-hidden="true"></i>{s.label}</span>}).collect_view()}
                <span class="sr-only">{summary}</span>
            </figcaption>
        </figure>
    }
}

/// Running total of estimated cost across the buckets.
#[component]
pub fn CostLine(bins: Signal<Vec<Bin>>, expected: Signal<u64>) -> impl IntoView {
    view! {
        <figure class="chart">
            {move || {
                let bins = bins.get();
                let priced: u64 = bins.iter().map(|b| b.priced).sum();
                if priced == 0 {
                    return view!{<div class="chart-empty">"No response in this session has an estimated cost."</div>}.into_any();
                }
                let mut running = 0u64;
                let points: Vec<(f64, u64)> = bins.iter().enumerate().map(|(i, b)| {
                    running = running.saturating_add(b.cost_usd_micros);
                    ((i as f64 + 1.0) / bins.len() as f64 * WIDTH, running)
                }).collect();
                let max = running.max(1);
                let y = |v: u64| HEIGHT - v as f64 / max as f64 * (HEIGHT - 4.0);
                let line: String = std::iter::once(format!("0,{HEIGHT}"))
                    .chain(points.iter().map(|(x, v)| format!("{x:.1},{:.1}", y(*v))))
                    .collect::<Vec<_>>()
                    .join(" ");
                let area = format!("{line} {WIDTH},{HEIGHT}");
                let partial = priced < expected.get();
                let total = if partial { format!("≥ {}", dollars(running)) } else { dollars(running) };
                let first = bins.first().map(|b| when(&bins, b.start_ms)).unwrap_or_default();
                let last = bins.last().map(|b| when(&bins, b.end_ms)).unwrap_or_default();
                let described = format!("Estimated cost reached {total} between {first} and {last} {}", crate::format::zone());
                view!{
                    <div class="chart-plot">
                        <span class="chart-max">{total}</span>
                        <svg viewBox=format!("0 0 {WIDTH} {HEIGHT}") preserveAspectRatio="none" aria-hidden="true">
                            <line class="chart-axis" x1="0" y1=HEIGHT x2=WIDTH y2=HEIGHT/>
                            <polygon class="series-area" points=area/>
                            <polyline class="series-line" points=line fill="none" vector-effect="non-scaling-stroke"/>
                        </svg>
                    </div>
                    <div class="chart-range"><time>{first}</time><time>{format!("{last} {}", crate::format::zone())}</time></div>
                    <figcaption class="chart-legend">
                        <span><i class="series-1" aria-hidden="true"></i>"Cumulative estimate"</span>
                        {partial.then(|| view!{<span class="chart-note">"Lower bound: some responses were not priced"</span>})}
                        <span class="sr-only">{described}</span>
                    </figcaption>
                }.into_any()
            }}
        </figure>
    }
}

/// Horizontal bars for counts by name.
#[component]
pub fn Ranking(
    rows: Signal<Vec<(String, u64)>>,
    #[prop(into)] empty: String,
    unit: &'static str,
) -> impl IntoView {
    view! {
        {move || {
            let rows = rows.get();
            let max = rows.iter().map(|r| r.1).max().unwrap_or(0);
            if max == 0 {
                return view!{<div class="chart-empty">{empty.clone()}</div>}.into_any();
            }
            view!{<ol class="ranking">
                {rows.into_iter().take(8).map(|(name, n)| { let tip = format!("{name}: {} {unit}", count(n)); view!{
                    <li title=tip>
                        <span class="ranking-name">{name}</span>
                        <span class="ranking-bar" aria-hidden="true"><i style:width=format!("{:.1}%", n as f64 / max as f64 * 100.0)></i></span>
                        <span class="ranking-value">{count(n)}</span>
                    </li>
                }}).collect_view()}
            </ol>}.into_any()
        }}
    }
}
