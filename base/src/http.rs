//! HTTP agents, all over the system's TLS library, which mail uses too.

use ureq::config::ConfigBuilder;
use ureq::tls::{TlsConfig, TlsProvider};
use ureq::typestate::AgentScope;

/// Settings for a new agent. ureq's own `config_builder` would choose a TLS library that is not built in, and panic at the first HTTPS call.
pub fn builder() -> ConfigBuilder<AgentScope> {
    ureq::Agent::config_builder().tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).build())
}

#[cfg(test)]
mod tests {
    /// Every agent comes from `builder`.
    #[test]
    fn no_agent_chooses_its_own_tls() -> std::io::Result<()> {
        let own = ["config_builder()", "new_with_defaults()", "ureq::get(", "ureq::post(", "ureq::agent("];
        let here = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
        for entry in std::fs::read_dir(here)?.chain(std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../src"))?) {
            let path = entry?.path();
            if path.is_file() && !path.ends_with("http.rs") {
                let text = std::fs::read_to_string(&path)?;
                for call in own {
                    assert!(!text.contains(call), "{} uses {call}", path.display());
                }
            }
        }
        Ok(())
    }

    /// A TLS handshake is tried without the network: a server that answers no TLS gives an error, not a panic.
    #[test]
    fn an_https_call_does_not_panic() -> std::io::Result<()> {
        use std::io::Write;
        let server = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("https://{}/", server.local_addr()?);
        let answer = std::thread::spawn(move || server.accept().and_then(|(mut socket, _)| socket.write_all(b"no TLS here\r\n")));
        let agent: ureq::Agent = super::builder().timeout_global(Some(std::time::Duration::from_secs(5))).build().into();
        assert!(agent.get(&url).call().is_err());
        answer.join().map_err(|_| std::io::Error::other("server panicked"))?
    }
}
