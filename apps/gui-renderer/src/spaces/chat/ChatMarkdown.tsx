// SPDX-License-Identifier: Apache-2.0

import { useEffect, useState } from "react";
import { Button } from "react-aria-components";
import { Skeleton } from "../../components/Skeleton";
import { sanitizeHttpUrl } from "../../ipc/tauriBridge";
import type {
  MarkdownBlockNode,
  MarkdownDocumentAst,
  MarkdownInlineNode,
  TransportAdapter,
} from "../../ipc/types";

export function CopyText({ text, label = "Copier" }: { text: string; label?: string }) {
  const [feedback, setFeedback] = useState<string | null>(null);
  async function copy() {
    try {
      await navigator.clipboard.writeText(text);
      setFeedback("Copié");
    } catch {
      setFeedback("Copie indisponible. Sélectionnez le texte pour le copier.");
    }
  }
  return (
    <span className="chat-copy-control">
      <Button
        className="chat-text-button"
        onPress={() => {
          void copy();
        }}
      >
        {label}
      </Button>
      {feedback ? <span role="status">{feedback}</span> : null}
    </span>
  );
}

function InlineContent({ nodes }: { nodes: readonly MarkdownInlineNode[] }) {
  return nodes.map((node, index) => {
    switch (node.kind) {
      case "text":
        return <span key={index}>{node.text}</span>;
      case "strong":
        return (
          <strong key={index}>
            <InlineContent nodes={node.children} />
          </strong>
        );
      case "emphasis":
        return (
          <em key={index}>
            <InlineContent nodes={node.children} />
          </em>
        );
      case "strikethrough":
        return (
          <del key={index}>
            <InlineContent nodes={node.children} />
          </del>
        );
      case "code":
        return <code key={index}>{node.text}</code>;
      case "link": {
        const href = sanitizeHttpUrl(node.href);
        return href === null ? (
          <span key={index}>
            <InlineContent nodes={node.children} />
          </span>
        ) : (
          <a
            key={index}
            href={href}
            title={node.title ?? undefined}
            target="_blank"
            rel="noopener noreferrer"
          >
            <InlineContent nodes={node.children} />
          </a>
        );
      }
      case "soft_break":
        return " ";
      case "hard_break":
        return <br key={index} />;
    }
  });
}

function Blocks({ blocks }: { blocks: readonly MarkdownBlockNode[] }) {
  return blocks.map((block, index) => {
    switch (block.kind) {
      case "heading":
        return block.level <= 2 ? (
          <h3 key={index}>
            <InlineContent nodes={block.children} />
          </h3>
        ) : (
          <h4 key={index}>
            <InlineContent nodes={block.children} />
          </h4>
        );
      case "paragraph":
        return (
          <p key={index}>
            <InlineContent nodes={block.children} />
          </p>
        );
      case "list": {
        const items = block.items.map((item, itemIndex) => (
          <li key={itemIndex}>
            <Blocks blocks={item} />
          </li>
        ));
        return block.ordered ? (
          <ol key={index} start={block.start}>
            {items}
          </ol>
        ) : (
          <ul key={index}>{items}</ul>
        );
      }
      case "blockquote":
        return (
          <blockquote key={index}>
            <Blocks blocks={block.children} />
          </blockquote>
        );
      case "code_block":
        return (
          <div className="chat-code" key={index}>
            <div className="chat-code-header">
              <span>{block.language ?? "Code"}</span>
              <CopyText text={block.code} label="Copier le code" />
            </div>
            {/* eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- Keyboard users need to scroll long code without moving the page. */}
            <pre tabIndex={0} aria-label="Bloc de code">
              <code>{block.code}</code>
            </pre>
          </div>
        );
      case "thematic_break":
        return <hr key={index} />;
      case "table":
        return (
          <div
            className="chat-table-scroll"
            key={index}
            // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- The table scroll region must be reachable by keyboard.
            tabIndex={0}
            role="region"
            aria-label="Tableau de la réponse"
          >
            <table>
              <thead>
                <tr>
                  {block.headers.map((cell, cellIndex) => (
                    <th key={cellIndex} scope="col">
                      <InlineContent nodes={cell} />
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {block.rows.map((row, rowIndex) => (
                  <tr key={rowIndex}>
                    {row.map((cell, cellIndex) => (
                      <td key={cellIndex}>
                        <InlineContent nodes={cell} />
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        );
    }
  });
}

export function ChatMarkdown({ body, transport }: { body: string; transport: TransportAdapter }) {
  const [parsed, setParsed] = useState<{ body: string; ast: MarkdownDocumentAst } | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  useEffect(() => {
    let active = true;
    void transport.renderMarkdownAst(body).then(
      (ast) => {
        if (active) setParsed({ body, ast });
      },
      () => {
        if (active) setFailed(body);
      },
    );
    return () => {
      active = false;
    };
  }, [body, transport]);
  if (parsed?.body !== body) {
    if (failed === body) {
      return (
        <p className="chat-message-body">
          {body}
          <small className="chat-markdown-fallback">
            Mise en forme indisponible. Texte intégral conservé.
          </small>
        </p>
      );
    }
    return (
      <Skeleton
        variant="inline"
        label="Mise en forme de la réponse…"
        className="chat-markdown-pending"
      />
    );
  }
  return (
    <div className="chat-markdown">
      <Blocks blocks={parsed.ast.blocks} />
      {parsed.ast.truncated ? (
        <p role="status" className="chat-muted">
          Mise en forme limitée à la taille autorisée.
        </p>
      ) : null}
    </div>
  );
}
