//! OpenThread Border Router control. Only use the published localhost API.
//! Never print response bodies: /node/dataset/active includes the network key.
use std::{
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use ureq::Agent;

const BASE: &str = "http://127.0.0.1:8081";
const ACTIVE: &str = "/node/dataset/active";
const STATE: &str = "/node/state";

pub struct Router(Agent, &'static str);

impl Router {
    pub fn new() -> Self {
        Self(
            Agent::config_builder()
                .proxy(None)
                .max_redirects(0)
                .timeout_global(Some(Duration::from_secs(5)))
                .build()
                .into(),
            BASE,
        )
    }

    // The controller joins the router's network namespace. The REST socket
    // listens on the container's private interface, not on its loopback.
    pub fn inside() -> Self {
        if crate::container::enabled() {
            return Self::new();
        }
        Self(Self::new().0, "http://10.0.2.100:8081")
    }

    fn get(&self, path: &str, accept: &str) -> Result<Option<String>> {
        let mut response = self
            .0
            .get(format!("{}{path}", self.1))
            .header("Accept", accept)
            .call()
            .context("Cannot query local OTBR on port 8081")?;
        match response.status().as_u16() {
            200 => Ok(Some(
                response
                    .body_mut()
                    .with_config()
                    .limit(8192)
                    .read_to_string()?,
            )),
            204 => Ok(None),
            n => bail!("Unexpected OTBR HTTP status {n}"),
        }
    }

    fn json(&self, path: &str) -> Result<Value> {
        let text = self
            .get(path, "application/json")?
            .context("Empty OTBR response")?;
        Ok(serde_json::from_str(&text)?)
    }

    pub fn state(&self) -> Result<String> {
        let value = self.json(STATE)?;
        let role = value.as_str().context("Missing Thread role")?;
        ensure!(
            attached(role) || matches!(role, "disabled" | "detached"),
            "Unrecognized Thread role"
        );
        Ok(role.to_owned())
    }

    pub fn check(&self) -> Result<()> {
        ensure!(
            attached(&self.state()?),
            "Thread isn't attached. Check the gateway with status."
        );
        Ok(())
    }

    pub fn status(&self) -> Result<String> {
        let role = self.state()?;
        if !attached(&role) {
            return Ok(format!("Thread {role}"));
        }
        let name = self.json("/node/network-name")?;
        Ok(format!(
            "Thread network {}  •  {role}",
            name.as_str().unwrap_or("?").escape_debug()
        ))
    }

    // OTBR generates the keys and selects a channel. No reset or overwrite path.
    pub fn create(&self, name: &str) -> Result<()> {
        validate_name(name)?;
        ensure!(self.1 == BASE, "Initialize Thread from the host workspace");
        crate::stack::verify_init()?;
        let version = self.json("/.well-known/thread/br-rest")?;
        ensure!(
            version["api"]["version"] == "0.6.0",
            "Use the pinned OTBR image with conditional dataset creation"
        );
        ensure!(
            self.state()? == "disabled" && self.get(ACTIVE, "text/plain")?.is_none(),
            "Already configured. Use up to resume the existing network."
        );
        let response = self
            .0
            .put(format!("{}{ACTIVE}", self.1))
            .header("Content-Type", "application/json")
            .header("If-None-Match", "*")
            .send(json!({"networkName":name}).to_string().as_bytes())?;
        ensure!(
            response.status().as_u16() == 201,
            "OTBR did not confirm network creation"
        );
        Ok(())
    }

    /// Resume an existing dataset. A fresh router must be initialized explicitly.
    pub fn resume(&self) -> Result<bool> {
        let mut role = self.state()?;
        if role == "disabled" {
            if self.get(ACTIVE, "text/plain")?.is_none() {
                return Ok(false);
            }
            let res = self
                .0
                .put(format!("{}{STATE}", self.1))
                .header("Content-Type", "application/json")
                .send(br#""enable""#.as_slice())?;
            ensure!(res.status().as_u16() == 200, "OTBR did not enable Thread");
        }
        let deadline = Instant::now() + Duration::from_secs(45);
        while !attached(&role) {
            ensure!(
                Instant::now() < deadline,
                "Thread did not attach. Check the radio and run status again."
            );
            thread::sleep(Duration::from_millis(500));
            role = self.state()?;
        }
        Ok(true)
    }

    pub fn dataset(&self) -> Result<String> {
        ensure!(
            attached(&self.state()?),
            "Thread isn't attached. Start the gateway first."
        );
        let value = self
            .get(ACTIVE, "text/plain")?
            .context("No active Thread dataset")?;
        let hex = value.trim();
        ensure!(
            (2..=508).contains(&hex.len())
                && hex.len().is_multiple_of(2)
                && hex.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid Thread dataset returned by OTBR"
        );
        Ok(hex.to_owned())
    }
}

fn validate_name(name: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty() && name.len() <= 16 && !name.chars().any(char::is_control),
        "Use a Thread name of 1 to 16 bytes without control characters"
    );
    Ok(())
}

fn attached(role: &str) -> bool {
    matches!(role, "child" | "router" | "leader")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_limited_by_utf8_bytes() {
        assert!(validate_name("MatterScout").is_ok());
        assert!(validate_name("0123456789abcdef").is_ok());
        for invalid in ["", "   ", "name\0", "0123456789abcdeπ"] {
            assert!(validate_name(invalid).is_err());
        }
    }

    #[test]
    fn only_connected_roles_are_ready() {
        for role in ["child", "router", "leader"] {
            assert!(attached(role));
        }
        for role in ["disabled", "detached", "unknown"] {
            assert!(!attached(role));
        }
    }
}
