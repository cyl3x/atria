//! Clients of the session's PipeWire: `pw-cat` streams turned into the nodes a session manager
//! would have configured and linked, since the session has none (docs/testing.md, "What is
//! private, what is real"). Every command names the session's socket itself, so none can reach
//! another PipeWire.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

use crate::{retry, timeout};

/// What makes streams and links in the session's PipeWire; made by
/// [`Session::streams`](crate::Session::streams).
#[derive(Debug, Clone)]
pub struct Streams {
    pub(crate) socket: PathBuf,
}

/// A stream of a running `pw-cat`, which ends when this is dropped.
#[derive(Debug)]
#[must_use = "the stream ends when this drops"]
pub struct Stream {
    child: Child,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // a test that panics must not leave streams behind; they end with the session anyway
        self.child.kill().unwrap_or_default();
    }
}

impl Stream {
    /// The process id of the stream's client, which PipeWire's client global names.
    #[must_use]
    pub fn pid(&self) -> u32 {
        self.child.id()
    }
}

/// Which way a [`Streams::stream`] flows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// The stream plays into the graph, as a source does.
    Playback,
    /// The stream records from the graph.
    Record,
}

impl Streams {
    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env("PIPEWIRE_REMOTE", &self.socket)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    /// Starts a mono stream that plays or records (`direction`), as the node `node`, with the extra
    /// node properties `properties` (`application.name=Recorder media.class=Video/Source`: no
    /// spaces inside a value), and configures its one port, as WirePlumber would. Its ports are
    /// then `node:capture_MONO` for a source class and `node:input_MONO` for a recording.
    ///
    /// Blocks while the stream appears; call it off an async runtime's thread.
    pub fn stream(&self, direction: Direction, node: &str, properties: &str) -> Stream {
        let output = direction == Direction::Playback;
        let mut command = self.command("pw-cat");
        command
            .args([if output { "-p" } else { "-r" }, "--raw", "--rate", "48000"])
            .args(["--channels", "1", "--format", "s16", "-P"])
            .arg(format!("{{ node.name={node} {properties} }}"))
            .arg(if output { "/dev/zero" } else { "/dev/null" });
        let stream = Stream {
            child: command
                .spawn()
                .unwrap_or_else(|error| panic!("running pw-cat: {error}")),
        };
        let id = self.node_id(node);
        let port_direction = if output { "Output" } else { "Input" };
        let status = self
            .command("pw-cli")
            .args(["set-param", &id.to_string(), "PortConfig"])
            .arg(format!(
                "{{ direction: {port_direction}, mode: dsp, format: {{ mediaType: audio, mediaSubtype: raw, format: F32P, rate: 48000, channels: 1, position: [ MONO ] }} }}"
            ))
            .status()
            .unwrap_or_else(|error| panic!("running pw-cli: {error}"));
        assert!(status.success(), "configuring the ports of {node}");
        stream
    }

    /// Starts a `pw-loopback` as one client with a mono capture stream `capture` and a source
    /// `source` (`Audio/Source`), and configures the ports of both, as WirePlumber does for a
    /// Bluetooth headset's loopback. The ports are `capture:input_MONO` and `source:capture_MONO`.
    ///
    /// Blocks while the nodes appear; call it off an async runtime's thread.
    pub fn loopback(&self, capture: &str, source: &str) -> Stream {
        let mut command = self.command("pw-loopback");
        command
            .args(["-c", "1"])
            .arg(format!(
                "--capture-props=node.name={capture} stream.capture.sink=false"
            ))
            .arg(format!(
                "--playback-props=node.name={source} media.class=Audio/Source"
            ));
        let stream = Stream {
            child: command
                .spawn()
                .unwrap_or_else(|error| panic!("running pw-loopback: {error}")),
        };
        for (node, direction) in [(capture, "Input"), (source, "Output")] {
            let id = self.node_id(node);
            let status = self
                .command("pw-cli")
                .args(["set-param", &id.to_string(), "PortConfig"])
                .arg(format!(
                    "{{ direction: {direction}, mode: dsp, format: {{ mediaType: audio, mediaSubtype: raw, format: F32P, rate: 48000, channels: 1, position: [ MONO ] }} }}"
                ))
                .status()
                .unwrap_or_else(|error| panic!("running pw-cli: {error}"));
            assert!(status.success(), "configuring the ports of {node}");
        }
        stream
    }

    /// The id of the node `name`, once the registry lists it.
    fn node_id(&self, name: &str) -> u32 {
        let listed = retry(timeout(), || {
            let dump = self
                .command("pw-dump")
                .stdout(Stdio::piped())
                .output()
                .map_err(|error| error.to_string())?;
            let objects: serde_json::Value =
                serde_json::from_slice(&dump.stdout).map_err(|error| error.to_string())?;
            objects
                .as_array()
                .into_iter()
                .flatten()
                .find(|object| {
                    object
                        .pointer("/info/props/node.name")
                        .and_then(serde_json::Value::as_str)
                        == Some(name)
                })
                .and_then(|object| object.get("id")?.as_u64())
                .and_then(|id| u32::try_from(id).ok())
                .ok_or_else(|| "not listed yet".to_owned())
        });
        listed.unwrap_or_else(|seen| panic!("PipeWire never listed the node {name}: {seen}"))
    }

    /// Links `output` to `input`, each `node:port`, as a session manager would.
    pub fn link(&self, output: &str, input: &str) {
        let status = self
            .command("pw-link")
            .args([output, input])
            .status()
            .unwrap_or_else(|error| panic!("running pw-link: {error}"));
        assert!(status.success(), "linking {output} to {input}");
    }

    /// Removes the link from `output` to `input`.
    pub fn unlink(&self, output: &str, input: &str) {
        let status = self
            .command("pw-link")
            .args(["-d", output, input])
            .status()
            .unwrap_or_else(|error| panic!("running pw-link: {error}"));
        assert!(status.success(), "unlinking {output} from {input}");
    }
}
