// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runs a TCP readiness server that alternates between ready and not ready.

use std::error::Error;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use health::{Aggregator, Health};
use health_probe::tcp::readiness_tokio;
use observed::Sink;
use tick::Clock;

const ADDRESS: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::UNSPECIFIED), 8081);
const ANVIL_ADDRESS: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
const DEMO_INTERVAL: Duration = Duration::from_secs(5);
const ANVIL_INTERVAL: Duration = Duration::from_millis(10);

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let aggregator = Aggregator::new(Sink::noop());
    let component = aggregator.component("demo");
    let mut monitor = aggregator.monitor();
    let mut publisher = component.publisher_with(Health::Unhealthy, [("demo", "not-ready")]);
    while monitor.state() != Health::Unhealthy {
        monitor.changed().await;
    }

    let anvil = std::env::var_os("ANVIL_EXAMPLE").is_some();
    let address = if anvil { ANVIL_ADDRESS } else { ADDRESS };
    let interval = if anvil { ANVIL_INTERVAL } else { DEMO_INTERVAL };
    let transitions = if anvil { 2 } else { usize::MAX };
    let mut ready = false;
    let mut server = Box::pin(readiness_tokio::serve(monitor, address, Clock::new_tokio()));

    println!("TCP readiness demo on {address}");
    println!("The port starts closed and changes state every {} seconds.", interval.as_secs_f32());

    for _ in 0..transitions {
        tokio::select! {
            result = &mut server => {
                result?;
                return Ok(());
            }
            () = tokio::time::sleep(interval) => {}
        }

        ready = !ready;
        let (health, label) = if ready {
            (Health::Healthy, "ready")
        } else {
            (Health::Unhealthy, "not-ready")
        };
        publisher.publish(health, [("demo", label)]);
        println!(
            "published {label}; the readiness listener will {}",
            if ready { "open" } else { "close" }
        );
    }

    Ok(())
}
