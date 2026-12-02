//! The modes' state and what the window shows of it, with no drawing and no
//! I/O: each flow takes the player's clicks and the background work's
//! results and returns the work to start, and the ui modules only read what
//! it holds.

pub mod banner;
pub mod checks;
pub mod closing;
pub mod elevation;
pub mod guest;
pub mod host;
pub mod link;
pub mod network;
pub mod session;
pub mod start;
pub mod step;

#[cfg(test)]
mod tests {
    /// Every flow module's source, by file name.
    const SOURCES: [(&str, &str); 11] = [
        ("banner.rs", include_str!("banner.rs")),
        ("checks.rs", include_str!("checks.rs")),
        ("closing.rs", include_str!("closing.rs")),
        ("elevation.rs", include_str!("elevation.rs")),
        ("guest.rs", include_str!("guest.rs")),
        ("host.rs", include_str!("host.rs")),
        ("link.rs", include_str!("link.rs")),
        ("network.rs", include_str!("network.rs")),
        ("session.rs", include_str!("session.rs")),
        ("start.rs", include_str!("start.rs")),
        ("step.rs", include_str!("step.rs")),
    ];

    #[test]
    fn no_flow_module_draws() {
        for (name, source) in SOURCES {
            assert!(!source.contains("egui"), "flow/{name} reaches for egui");
        }
    }

    #[test]
    fn no_flow_module_reads_or_changes_the_machine() {
        // The window carries out this work through `run` and `app`.
        const EFFECTS: [&str; 8] = [
            "hosts::status(",
            "vpn::adapters(",
            "netcheck::read(",
            "run_cli(",
            "Server::start(",
            "Levels::installed(",
            "std::fs",
            "std::process",
        ];
        for (name, source) in SOURCES {
            for effect in EFFECTS {
                assert!(!source.contains(effect), "flow/{name} calls {effect}");
            }
        }
    }
}
