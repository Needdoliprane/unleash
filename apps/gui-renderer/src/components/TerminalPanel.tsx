// SPDX-License-Identifier: Apache-2.0

import { useEffect, useMemo, useRef, useState } from "react";
import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { Button } from "react-aria-components";
import { buildSendTerminalInputCommand } from "../ipc/terminalInput";
import type { CommandReceipt, TerminalProjection, TransportAdapter } from "../ipc/types";
import { extractErrorDetails } from "../spaces/shared";

/**
 * Intercepter `document.createElement("style")` pour que le moteur DOM de xterm.js
 * n'injecte jamais de balise `<style>` en ligne bloquée par `style-src` (`GUI-007`, `A04-101`).
 */
export function createCspSafeXtermDocument(baseDocument: Document): Document {
  return new Proxy(baseDocument, {
    get(target, prop) {
      if (prop === "createElement") {
        return (tagName: string, options?: ElementCreationOptions) => {
          if (tagName.toLowerCase() === "style") {
            const placeholder = target.createElement("span");
            placeholder.hidden = true;
            placeholder.setAttribute("aria-hidden", "true");
            placeholder.className = "xterm-neutralized-style";
            return placeholder;
          }
          return target.createElement(tagName, options);
        };
      }
      const value: unknown = Reflect.get(target, prop, target);
      return typeof value === "function"
        ? (value as (...args: unknown[]) => unknown).bind(target)
        : value;
    },
  });
}

function fitColsForWidth(hostWidthPx: number): number {
  if (!Number.isFinite(hostWidthPx) || hostWidthPx <= 0) {
    return 64;
  }
  return Math.max(18, Math.min(120, Math.floor((hostWidthPx - 24) / 9)));
}

type TerminalPanelProps = {
  terminal: TerminalProjection | null;
  transport: TransportAdapter;
  emptyLabel?: string;
  showInput?: boolean;
  onInputSent?: () => void;
};

export function TerminalPanel({
  terminal,
  transport,
  emptyLabel = "Aucun terminal PTY actif rattaché au daemon.",
  showInput = true,
  onInputSent,
}: TerminalPanelProps) {
  const xtermHostRef = useRef<HTMLDivElement | null>(null);
  const terminalInstanceRef = useRef<Terminal | null>(null);
  const ptyInputRef = useRef<HTMLInputElement | null>(null);
  const [commandInput, setCommandInput] = useState("");
  const [inputSeq, setInputSeq] = useState<number>(terminal?.nextInputSeq ?? 1);
  const [extraLinesState, setExtraLinesState] = useState<{
    key: string;
    lines: string[];
  }>({ key: "", lines: [] });
  const [lastReceipt, setLastReceipt] = useState<CommandReceipt | null>(null);
  const [statusMessage, setStatusMessage] = useState<string>("Lecture bornée active");

  const terminalKey = terminal
    ? `${terminal.terminalId ?? "proc"}:${terminal.processRunUuid}:${String(terminal.fence)}`
    : "none";

  const lines = useMemo<readonly string[]>(() => {
    const base = terminal?.initialLines ?? [];
    const extra = extraLinesState.key === terminalKey ? extraLinesState.lines : [];
    return [...base, ...extra].slice(-2000);
  }, [extraLinesState, terminal, terminalKey]);

  useEffect(() => {
    setInputSeq(terminal?.nextInputSeq ?? 1);
  }, [terminalKey, terminal?.nextInputSeq]);

  useEffect(() => {
    const host = xtermHostRef.current;
    if (!host || !terminal) {
      return;
    }

    let instance: Terminal | null = null;
    let resizeObserver: ResizeObserver | null = null;
    try {
      const initialCols = fitColsForWidth(host.clientWidth);
      instance = new Terminal({
        convertEol: true,
        disableStdin: true,
        scrollback: 2000,
        allowProposedApi: false,
        documentOverride: createCspSafeXtermDocument(host.ownerDocument),
        fontFamily: '"Courier New", monospace',
        fontSize: 15,
        theme: {
          background: "#11151d",
          foreground: "#f5f5f0",
          cursor: "#f5f5f0",
          cursorAccent: "#11151d",
          selectionBackground: "#264f78",
        },
        // Neutralise explicitement les liens OSC 8 (ADR-03).
        linkHandler: {
          activate: () => {},
        },
        rows: 10,
        cols: initialCols,
      });
      instance.open(host);
      for (const line of terminal.initialLines) {
        instance.writeln(line);
      }
      terminalInstanceRef.current = instance;
      if (typeof ResizeObserver === "function") {
        resizeObserver = new ResizeObserver((entries) => {
          const width = entries[0]?.contentRect.width ?? host.clientWidth;
          const nextCols = fitColsForWidth(width);
          if (instance && instance.cols !== nextCols) {
            instance.resize(nextCols, 10);
          }
        });
        resizeObserver.observe(host);
      }
    } catch {
      // Environnement headless sans Canvas 2D (ex: jsdom) : le miroir texte accessible prend le relais.
      terminalInstanceRef.current = null;
    }

    return () => {
      resizeObserver?.disconnect();
      terminalInstanceRef.current = null;
      instance?.dispose();
    };
  }, [terminal]);

  if (!terminal) {
    return (
      <section className="panel-card terminal-output-panel" aria-labelledby="terminal-panel-title">
        <div className="panel-header">
          <div>
            <h2 id="terminal-panel-title" className="panel-title">
              Terminal
            </h2>
          </div>
          <span className="badge">Inactif</span>
        </div>
        <p className="space-empty-note" role="status" data-testid="terminal-empty-state">
          {emptyLabel}
        </p>
      </section>
    );
  }

  const effectiveSeq = Math.max(inputSeq, terminal.nextInputSeq ?? 1);
  const canSend = Boolean(
    terminal.projectId && terminal.terminalId && terminal.leaseId && commandInput.trim().length > 0,
  );

  const handleSendCommand = async (): Promise<void> => {
    const command = buildSendTerminalInputCommand({
      projectId: terminal.projectId ?? null,
      terminalId: terminal.terminalId ?? null,
      processRunUuid: terminal.processRunUuid,
      leaseId: terminal.leaseId,
      fence: terminal.fence,
      controlRevision: terminal.controlRevision ?? terminal.fence,
      inputSeq: effectiveSeq,
      inputText: commandInput,
    });
    if (!command) {
      return;
    }
    try {
      const receipt = await transport.submitCommand("SendTerminalInput", command);
      setLastReceipt(receipt);
      if (receipt.state === "accepted" || receipt.state === "completed") {
        const echoLine = `> [SendTerminalInput seq=${String(effectiveSeq)}] ${commandInput.trim()}`;
        terminalInstanceRef.current?.writeln(echoLine);
        setExtraLinesState((prev) => ({
          key: terminalKey,
          lines: prev.key === terminalKey ? [...prev.lines, echoLine].slice(-2000) : [echoLine],
        }));
        setStatusMessage(`Reçu ${receipt.state} (${receipt.receipt_id})`);
        setCommandInput("");
        setInputSeq(effectiveSeq + 1);
        onInputSent?.();
      } else {
        setStatusMessage(`Envoi refusé (${receipt.state})`);
        ptyInputRef.current?.focus();
      }
    } catch (error) {
      const details = extractErrorDetails(error);
      setStatusMessage(`Échec envoi PTY : ${details.message}`);
      ptyInputRef.current?.focus();
    }
  };

  return (
    <section className="panel-card terminal-output-panel" aria-labelledby="terminal-panel-title">
      <div className="panel-header">
        <div>
          <h2 id="terminal-panel-title" className="panel-title">
            Terminal
          </h2>
          <details className="local-disclosure">
            <summary>Détails techniques du terminal</summary>
            <p className="mono" style={{ margin: "4px 0 0 0" }}>
              process_run_uuid={terminal.processRunUuid} · worktree={terminal.worktree} · bail=
              {terminal.leaseId ?? "non acquis"} (barrière {terminal.fence})
            </p>
          </details>
        </div>
        {showInput ? (
          <div className="header-meta">
            <span className="badge" role="status">
              {statusMessage}
            </span>
          </div>
        ) : null}
      </div>

      <div
        ref={xtermHostRef}
        className="xterm-host"
        data-testid="xterm-container"
        role="region"
        aria-label="Vue émulateur terminal"
      />

      <details className="local-disclosure terminal-text-view">
        <summary>Sortie en texte</summary>
        <pre className="mono space-code-preview" aria-label="Journal textuel borné du terminal">
          {lines.join("\n")}
        </pre>
      </details>

      {showInput ? (
        <form
          className="space-inline-form space-mt-2"
          onSubmit={(event) => {
            event.preventDefault();
            void handleSendCommand();
          }}
        >
          <label className="space-field">
            <span>Commande</span>
            <input
              ref={ptyInputRef}
              className="control-input mono"
              data-testid="terminals-pty-input"
              value={commandInput}
              placeholder="Saisir une commande"
              onChange={(e) => {
                setCommandInput(e.currentTarget.value);
              }}
            />
          </label>
          <Button
            type="submit"
            className="control-button control-button-primary"
            isDisabled={!canSend}
          >
            Envoyer au terminal
          </Button>
        </form>
      ) : null}

      {lastReceipt ? (
        <p className="mono" style={{ marginTop: "8px", marginBottom: 0 }}>
          Dernier reçu : {lastReceipt.receipt_id} · état={lastReceipt.state} · rev=
          {lastReceipt.new_revision}
        </p>
      ) : null}
    </section>
  );
}
