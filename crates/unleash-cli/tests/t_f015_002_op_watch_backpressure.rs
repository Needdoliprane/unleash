// SPDX-License-Identifier: Apache-2.0
//! T-F015-002 / AC-F015-002 / REQ-CLI-002 : interruption du watch sous pression sur stdout.

#[path = "op_harness.rs"]
mod op_harness;

use std::error::Error;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use op_harness::{TestDaemon, single_document};
use rustix::fs::{OFlags, fcntl_getfl};
use serde_json::{Value, json};
use unleash_domain::Sequence;
use unleash_protocol::{EventCursor, MAX_FRAME_BYTES, ProtocolVersion};

const OUTPUT_WAIT: Duration = Duration::from_secs(5);

struct WatchChild(Child);

impl WatchChild {
    fn spawn(
        daemon: &TestDaemon,
        start: EventCursor,
        writer: &UnixStream,
        diagnostic_writer: UnixStream,
    ) -> Result<Self, Box<dyn Error>> {
        let after = serde_json::to_string(&start)?;
        let child_output = writer.try_clone()?;
        Ok(Self(
            Command::new(env!("CARGO_BIN_EXE_unleash"))
                .arg("--socket")
                .arg(daemon.socket_path())
                .args(["op", "watch", "--after", &after])
                .stdin(Stdio::null())
                .stdout(Stdio::from(OwnedFd::from(child_output)))
                .stderr(Stdio::from(OwnedFd::from(diagnostic_writer)))
                .spawn()?,
        ))
    }

    fn wait_for_exit(&mut self, expectation: &str) -> io::Result<ExitStatus> {
        let deadline = Instant::now() + OUTPUT_WAIT;
        loop {
            if let Some(status) = self.0.try_wait()? {
                return Ok(status);
            }
            assert!(Instant::now() < deadline, "{expectation}");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for WatchChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn check_backpressure(
    reader: &mut UnixStream,
    writer: &mut UnixStream,
    payload: &str,
) -> io::Result<()> {
    reader.set_nonblocking(true)?;
    writer.set_nonblocking(true)?;
    assert!(
        writer
            .write_all(payload.as_bytes())
            .is_err_and(|error| error.kind() == ErrorKind::WouldBlock),
        "la charge doit saturer la paire Unix réelle"
    );
    let mut buffered = Vec::new();
    assert!(
        reader
            .read_to_end(&mut buffered)
            .is_err_and(|error| error.kind() == ErrorKind::WouldBlock)
    );
    assert!(
        !buffered.is_empty() && buffered.len() + 1 < payload.len(),
        "un seul octet lu ne suffit pas à rendre possible la livraison complète"
    );
    reader.set_nonblocking(false)?;
    writer.set_nonblocking(false)
}

fn observable_file_flags(stream: &UnixStream) -> io::Result<OFlags> {
    // Sur macOS (XNU), le premier write(2) pose le bit interne FWRITTEN (0x10000) dans F_GETFL,
    // que `OFlags::all()` retient dans rustix/bitflags. Masquer explicitement sur les drapeaux
    // de statut POSIX observables (ACCMODE, NONBLOCK, APPEND, SYNC, DSYNC) exclut ce bit noyau.
    let mask = OFlags::ACCMODE | OFlags::NONBLOCK | OFlags::APPEND | OFlags::SYNC | OFlags::DSYNC;
    Ok(fcntl_getfl(stream)? & mask)
}

fn read_record(reader: &mut impl BufRead) -> io::Result<Value> {
    let mut line = String::new();
    reader.read_line(&mut line)?;
    assert!(line.ends_with('\n'), "enregistrement NDJSON incomplet");
    serde_json::from_str(&line).map_err(io::Error::other)
}

#[test]
fn t_f015_002_op_watch_interrupts_under_output_backpressure() -> Result<(), Box<dyn Error>> {
    let daemon = TestDaemon::start();
    let start = EventCursor::new(daemon.stream_id(), Sequence::new(0));
    let (mut output, mut writer) = UnixStream::pair()?;

    // Mesure sans présupposer la capacité du canal. Le grand événement tient dans une trame IPC.
    let large_payload = "x".repeat(MAX_FRAME_BYTES / 2);
    let large_payload_len = large_payload.len();
    check_backpressure(&mut output, &mut writer, &large_payload)?;
    let writer_flags = observable_file_flags(&writer)?;
    assert!(!writer_flags.contains(OFlags::NONBLOCK));
    output.set_read_timeout(Some(OUTPUT_WAIT))?;
    let (mut diagnostics, diagnostic_writer) = UnixStream::pair()?;
    diagnostics.set_read_timeout(Some(OUTPUT_WAIT))?;
    let mut output = BufReader::new(output);
    let mut watch = WatchChild::spawn(&daemon, start, &writer, diagnostic_writer)?;
    assert_eq!(
        read_record(&mut output)?,
        json!({
            "protocol_version": ProtocolVersion.as_str(),
            "kind": "started",
            "cursor": start,
        })
    );
    assert_eq!(
        observable_file_flags(&writer)?,
        writer_flags,
        "watch a changé les flags de l'extrémité conservée par l'autre écrivain"
    );
    let first_payload = json!({"text": "première ligne livrée"});
    let first_sequence = daemon.emit_event("WatchFixture", first_payload.clone());
    let last_delivered = EventCursor::new(daemon.stream_id(), Sequence::new(first_sequence));
    let delivered = read_record(&mut output)?;
    assert_eq!(delivered.get("kind"), Some(&json!("event")));
    assert_eq!(delivered.get("cursor"), Some(&json!(last_delivered)));
    assert_eq!(delivered.pointer("/event/payload"), Some(&first_payload));
    assert!(output.buffer().is_empty());

    // Le premier octet du deuxième événement atteste l'entrée dans son écriture.
    // Lire sur le flux brut évite que BufReader libère davantage de place.
    daemon.emit_event("WatchFixture", json!({"text": large_payload}));
    let mut prefix = [0];
    output.get_mut().read_exact(&mut prefix)?;
    assert_eq!(prefix, [b'{']);
    assert!(
        watch.0.try_wait()?.is_none(),
        "la CLI doit encore être active"
    );
    assert!(
        Command::new("/bin/kill")
            .args(["-TERM", &watch.0.id().to_string()])
            .status()?
            .success(),
        "l'interruption doit être remise au seul processus CLI de la fixture"
    );

    // Le lecteur de stdout reste ouvert sans lire jusqu'au verdict sur l'arrêt.
    assert_eq!(
        watch
            .wait_for_exit(
                "la CLI ne quitte pas après SIGTERM tant que stdout reste ouvert et saturé",
            )?
            .code(),
        Some(0)
    );
    assert_eq!(observable_file_flags(&writer)?, writer_flags);
    let mut diagnostic = String::new();
    diagnostics.read_to_string(&mut diagnostic)?;
    assert_eq!(
        single_document(&diagnostic),
        json!({"diagnostic": "interrupted", "signal": "terminate", "cursor": last_delivered})
    );
    drop(writer);
    let mut partial_record = Vec::new();
    output.read_to_end(&mut partial_record)?;
    assert!(
        partial_record.len() + 1 < large_payload_len && !partial_record.contains(&b'\n'),
        "le deuxième enregistrement ne doit pas avoir été livré entier"
    );
    assert!(daemon.commands().is_empty());
    assert_eq!(daemon.effects(), 0);
    Ok(())
}

#[test]
fn t_f015_002_op_watch_resumes_nonblocking_stdout() -> Result<(), Box<dyn Error>> {
    let daemon = TestDaemon::start();
    let start = EventCursor::new(daemon.stream_id(), Sequence::new(0));
    let (mut output, mut writer) = UnixStream::pair()?;
    let payload = "x".repeat(MAX_FRAME_BYTES / 2);
    check_backpressure(&mut output, &mut writer, &payload)?;
    writer.set_nonblocking(true)?;
    let writer_flags = observable_file_flags(&writer)?;
    assert!(writer_flags.contains(OFlags::NONBLOCK));

    output.set_read_timeout(Some(OUTPUT_WAIT))?;
    let (mut diagnostics, diagnostic_writer) = UnixStream::pair()?;
    let mut output = BufReader::new(output);
    let mut watch = WatchChild::spawn(&daemon, start, &writer, diagnostic_writer)?;
    assert_eq!(
        read_record(&mut output)?,
        json!({"protocol_version": ProtocolVersion.as_str(), "kind": "started", "cursor": start})
    );
    let sequence = daemon.emit_event("WatchFixture", json!({"text": payload.as_str()}));
    let mut prefix = [0];
    output.get_mut().read_exact(&mut prefix)?;
    assert_eq!(prefix, [b'{']);

    // Le reste de la ligne excède la capacité mesurée. Tant que le lecteur ne draine
    // rien, la CLI doit attendre sans convertir WouldBlock en erreur de sortie.
    diagnostics.set_read_timeout(Some(Duration::from_secs(1)))?;
    assert!(
        diagnostics.read(&mut [0]).is_err_and(|error| matches!(
            error.kind(),
            ErrorKind::WouldBlock | ErrorKind::TimedOut
        )),
        "une sortie non bloquante saturée doit rester en attente sans diagnostic"
    );
    assert!(watch.0.try_wait()?.is_none(), "la CLI doit rester active");
    assert_eq!(observable_file_flags(&writer)?, writer_flags);

    let mut line = String::from("{");
    output.read_line(&mut line)?;
    assert!(
        line.ends_with('\n'),
        "la ligne en attente doit reprendre et se terminer"
    );
    let delivered: Value = serde_json::from_str(&line)?;
    let cursor = EventCursor::new(daemon.stream_id(), Sequence::new(sequence));
    assert_eq!(delivered.get("kind"), Some(&json!("event")));
    assert_eq!(delivered.get("cursor"), Some(&json!(cursor)));
    assert!(
        delivered
            .pointer("/event/payload/text")
            .and_then(Value::as_str)
            == Some(payload.as_str()),
        "la ligne reprise doit porter les octets de l'événement d'origine"
    );

    diagnostics.set_read_timeout(Some(OUTPUT_WAIT))?;
    drop(output);
    daemon.emit_event("WatchFixture", json!({"text": "sortie fermée"}));
    assert_eq!(
        watch
            .wait_for_exit("la fermeture de stdout doit terminer watch")?
            .code(),
        Some(0)
    );
    assert_eq!(observable_file_flags(&writer)?, writer_flags);
    let mut diagnostic = String::new();
    diagnostics.read_to_string(&mut diagnostic)?;
    assert!(diagnostic.is_empty(), "BrokenPipe doit rester silencieux");
    assert!(daemon.commands().is_empty());
    assert_eq!(daemon.effects(), 0);
    Ok(())
}
