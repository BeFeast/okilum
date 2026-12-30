//! Debug-only synthetic server. Build and run on a development/build host.
#[cfg(debug_assertions)]
use okilum_core::remote_log::fake::{record, FakeKibana, Scenario};
#[cfg(debug_assertions)]
use std::{thread, time::Duration};

#[cfg(debug_assertions)]
fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let address = args.next().unwrap_or_else(|| "127.0.0.1:5609".into());
    anyhow::ensure!(
        address.parse::<std::net::SocketAddr>()?.ip().is_loopback(),
        "Bind only to loopback"
    );
    let mode = args.next().unwrap_or_else(|| "sync".into());
    let scenario = match mode.as_str() {
        "sync" | "investigation" | "live" => Scenario::default(),
        "catalog-403" => Scenario { catalog_status: Some(403), ..Default::default() },
        "catalog-404" => Scenario { catalog_status: Some(404), ..Default::default() },
        "catalog-empty" => Scenario { catalog_empty: true, ..Default::default() },
        "catalog-malformed" => Scenario { catalog_malformed: true, ..Default::default() },
        "async" => Scenario {
            async_polls: 3,
            ..Default::default()
        },
        "partial-id" => Scenario {
            async_polls: 3,
            partial_with_id: true,
            ..Default::default()
        },
        "partial" => Scenario {
            partial: true,
            ..Default::default()
        },
        "timeout" => Scenario {
            never_complete: true,
            ..Default::default()
        },
        "legacy" => Scenario {
            legacy_total: true,
            ..Default::default()
        },
        "lower-bound" => Scenario {
            lower_bound: true,
            ..Default::default()
        },
        _ => anyhow::bail!(
            "Scenario: sync | investigation | live | async | partial-id | partial | timeout | legacy | lower-bound | catalog-403 | catalog-404 | catalog-empty | catalog-malformed"
        ),
    };
    let observe =
        std::env::var_os("OKILUM_FAKE_KIBANA_LOG_REQUESTS").map(|_| log_request as fn(&str, &str));
    if mode == "live" {
        let [after_flag, after, for_flag, duration] =
            args.collect::<Vec<_>>().try_into().map_err(|_| {
                anyhow::anyhow!(
                    "Usage: fake_kibana ADDRESS live --outage-after SECONDS --outage-for SECONDS"
                )
            })?;
        anyhow::ensure!(
            after_flag == "--outage-after" && for_flag == "--outage-for",
            "Expected --outage-after and --outage-for in seconds"
        );
        let after = after.parse::<u32>()?;
        let duration = duration.parse::<u32>()?;
        anyhow::ensure!(after > 0 && duration > 0, "Outage times must be positive");
        let server = FakeKibana::start_with_request_observer(&address, 603, scenario, observe)?;
        return run_live(
            &server,
            Duration::from_secs(after.into()),
            Duration::from_secs(duration.into()),
        );
    }
    anyhow::ensure!(args.next().is_none(), "Unexpected argument");
    let server = FakeKibana::start_with_request_observer(&address, 603, scenario, observe)?;
    println!("Endpoint: {}\nIndex: remote-*:events\nTime: 2026-11-01T00:00:00Z to 2026-11-05T00:00:00Z\nAPI key: test-secret\nSynthetic only; adds one current and one late event every two seconds", server.endpoint);
    if mode == "investigation" {
        server.state.lock().unwrap().records = (0..603)
            .map(okilum_core::remote_log::fake::investigation_record)
            .collect();
    }
    let mut next = 603;
    loop {
        thread::sleep(Duration::from_secs(2));
        let make = |id| {
            if mode == "investigation" {
                okilum_core::remote_log::fake::investigation_record(id)
            } else {
                record(id)
            }
        };
        let mut current = make(next);
        let now = time::OffsetDateTime::now_utc();
        current["_source"]["@timestamp"] =
            serde_json::json!(now.format(&time::format_description::well_known::Rfc3339)?);
        current["sort"][0] = serde_json::json!(i64::try_from(now.unix_timestamp_nanos())?);
        server.add(current);
        next += 1;
        server.add(make(next));
        next += 1;
    }
}

#[cfg(debug_assertions)]
fn log_request(method: &str, path: &str) {
    let arrival = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    println!("request {arrival} {method} {path}");
}

#[cfg(debug_assertions)]
fn run_live(server: &FakeKibana, after: Duration, outage: Duration) -> anyhow::Result<()> {
    use serde_json::json;
    use time::format_description::well_known::Rfc3339;

    let event = |id, timestamp: &str, details| -> anyhow::Result<_> {
        let mut hit = record(id);
        let time = time::OffsetDateTime::parse(timestamp, &Rfc3339)?;
        hit["_source"]["@timestamp"] = json!(timestamp);
        hit["_source"]["details"] = json!(details);
        hit["sort"][0] = json!(i64::try_from(time.unix_timestamp_nanos())?);
        Ok(hit)
    };
    // Both later arrivals sort behind the already loaded marker, but ahead of
    // the bulk fixture rows so all three can be seen without scrolling.
    server.add(event(603, "2026-11-04T00:00:03Z", "Already indexed")?);
    let late = event(604, "2026-11-04T00:00:01Z", "Late arrival")?;
    let during = event(605, "2026-11-04T00:00:02Z", "Outage arrival")?;
    println!(
        "Endpoint: {}\nWaiting for the initial history search",
        server.endpoint
    );
    while server.state.lock().unwrap().searches == 0 {
        thread::sleep(Duration::from_millis(20));
    }
    let halfway = after / 2;
    thread::sleep(halfway);
    server.add(late);
    println!("Late arrival indexed");
    thread::sleep(after - halfway);
    server.set_disconnected(true);
    println!("Outage started");
    let halfway = outage / 2;
    thread::sleep(halfway);
    server.add(during);
    println!("Event indexed during outage");
    thread::sleep(outage - halfway);
    server.set_disconnected(false);
    println!("Outage ended");
    loop {
        thread::park();
    }
}
#[cfg(not(debug_assertions))]
fn main() {
    eprintln!("The fake Kibana server is available only in debug builds");
}
