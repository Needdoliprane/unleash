// SPDX-License-Identifier: Apache-2.0
import { useEffect, useId, useRef } from "react";
import { MergeView } from "@codemirror/merge";
import { EditorState } from "@codemirror/state";
import { EditorView } from "@codemirror/view";
import { sanitizeHttpUrl } from "../ipc/tauriBridge";
import type {
  DiffDocument,
  MarkdownBlockNode,
  MarkdownDocumentAst,
  MarkdownInlineNode,
} from "../ipc/types";

type DiffAndReportPanelProps = {
  diff: DiffDocument | null;
  reportAst: MarkdownDocumentAst | null;
  mode?: "both" | "diff" | "report";
  diffEmptyLabel?: string;
  reportEmptyLabel?: string;
  diffBadgeLabel?: string | undefined;
  diffSubtitle?: string | undefined;
  diffErrorLabel?: string | null;
  reportErrorLabel?: string | null;
};

function renderInlineNodes(nodes: readonly MarkdownInlineNode[], keyPrefix: string) {
  return nodes.map((node, index) => {
    const key = `${keyPrefix}-i-${String(index)}`;
    switch (node.kind) {
      case "text":
        return <span key={key}>{node.text}</span>;
      case "strong":
        return <strong key={key}>{renderInlineNodes(node.children, key)}</strong>;
      case "emphasis":
        return <em key={key}>{renderInlineNodes(node.children, key)}</em>;
      case "strikethrough":
        return <del key={key}>{renderInlineNodes(node.children, key)}</del>;
      case "code":
        return (
          <code key={key} className="mono">
            {node.text}
          </code>
        );
      case "link": {
        const safeHref = sanitizeHttpUrl(node.href);
        if (safeHref === null) {
          return (
            <span key={key} className="badge badge-danger">
              [URL non sûre neutralisée] {renderInlineNodes(node.children, key)}
            </span>
          );
        }
        return (
          <a
            key={key}
            href={safeHref}
            title={node.title ?? undefined}
            rel="noopener noreferrer"
            target="_blank"
          >
            {renderInlineNodes(node.children, key)}
          </a>
        );
      }
      case "soft_break":
        return " ";
      case "hard_break":
        return <br key={key} />;
    }
  });
}

function renderBlockNodes(blocks: readonly MarkdownBlockNode[], keyPrefix: string) {
  return blocks.map((block, index) => {
    const key = `${keyPrefix}-b-${String(index)}`;
    switch (block.kind) {
      case "heading": {
        const content = renderInlineNodes(block.children, key);
        if (block.level === 1) return <h3 key={key}>{content}</h3>;
        if (block.level === 2) return <h4 key={key}>{content}</h4>;
        return <h5 key={key}>{content}</h5>;
      }
      case "paragraph":
        return <p key={key}>{renderInlineNodes(block.children, key)}</p>;
      case "list": {
        const listItems = block.items.map((itemBlocks, itemIdx) => (
          <li key={`${key}-li-${String(itemIdx)}`}>
            {renderBlockNodes(itemBlocks, `${key}-li-${String(itemIdx)}`)}
          </li>
        ));
        return block.ordered ? (
          <ol key={key} start={block.start}>
            {listItems}
          </ol>
        ) : (
          <ul key={key}>{listItems}</ul>
        );
      }
      case "blockquote":
        return (
          <blockquote key={key} className="markdown-blockquote">
            {renderBlockNodes(block.children, key)}
          </blockquote>
        );
      case "code_block":
        return (
          <pre key={key} className="mono markdown-pre">
            <code>{block.code}</code>
          </pre>
        );
      case "thematic_break":
        return <hr key={key} />;
      case "table":
        return (
          <table key={key} className="markdown-table">
            <thead>
              <tr>
                {block.headers.map((cell, cIdx) => (
                  <th key={`${key}-th-${String(cIdx)}`} className="markdown-th">
                    {renderInlineNodes(cell, `${key}-th-${String(cIdx)}`)}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {block.rows.map((row, rIdx) => (
                <tr key={`${key}-tr-${String(rIdx)}`}>
                  {row.map((cell, cIdx) => (
                    <td key={`${key}-td-${String(rIdx)}-${String(cIdx)}`} className="markdown-td">
                      {renderInlineNodes(cell, `${key}-td-${String(rIdx)}-${String(cIdx)}`)}
                    </td>
                  ))}
                </tr>
              ))}
            </tbody>
          </table>
        );
    }
  });
}

export function DiffAndReportPanel({
  diff,
  reportAst,
  mode = "both",
  diffEmptyLabel = "Aucun diff d'espace de travail disponible.",
  reportEmptyLabel = "Aucun rapport généré pour le moment.",
  diffBadgeLabel,
  diffSubtitle,
  diffErrorLabel = null,
  reportErrorLabel = null,
}: DiffAndReportPanelProps) {
  const diffTitleId = useId();
  const reportTitleId = useId();
  const mergeHostRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    const container = mergeHostRef.current;
    if (!container || !diff) {
      return;
    }

    const supportsConstructableShadow =
      typeof container.attachShadow === "function" &&
      typeof CSSStyleSheet !== "undefined" &&
      "adoptedStyleSheets" in Document.prototype;
    let hostRoot: ShadowRoot | null = null;
    let mountParent: HTMLElement = container;
    if (supportsConstructableShadow) {
      const shadow = container.shadowRoot ?? container.attachShadow({ mode: "open" });
      const inner = document.createElement("div");
      shadow.replaceChildren(inner);
      hostRoot = shadow;
      mountParent = inner;
    }

    const view = new MergeView({
      a: {
        doc: diff.originalText,
        extensions: [
          EditorState.readOnly.of(true),
          EditorView.editable.of(false),
          EditorView.contentAttributes.of({ "aria-label": "Révision de base du diff" }),
        ],
      },
      b: {
        doc: diff.modifiedText,
        extensions: [
          EditorState.readOnly.of(true),
          EditorView.editable.of(false),
          EditorView.contentAttributes.of({ "aria-label": "Révision cible du diff" }),
        ],
      },
      parent: mountParent,
      ...(hostRoot ? { root: hostRoot } : {}),
    });

    return () => {
      view.destroy();
      if (hostRoot) {
        hostRoot.replaceChildren();
      }
    };
  }, [diff, mode]);

  return (
    <div className={mode === "both" ? "split-grid" : undefined}>
      {mode !== "report" ? (
        <section className="panel-card" aria-labelledby={diffTitleId}>
          <div className="panel-header">
            <div>
              <h2 id={diffTitleId} className="panel-title">
                {diff
                  ? `${diff.title} (${diff.totalLines.toLocaleString("fr-FR")} ligne${diff.totalLines > 1 ? "s" : ""})`
                  : "Modifications Git"}
              </h2>
              {diff ? (
                <details className="space-mt-2">
                  <summary>Détails techniques</summary>
                  <p className="mono">
                    {diff.path} ({diff.baseRevision} → {diff.targetRevision})
                  </p>
                </details>
              ) : diffSubtitle ? (
                <p className="space-subtitle">{diffSubtitle}</p>
              ) : null}
            </div>
            <span className="badge">
              {diff
                ? "Lecture seule"
                : diffErrorLabel
                  ? "Erreur"
                  : (diffBadgeLabel ?? "Indisponible")}
            </span>
          </div>
          {diff ? (
            <div
              ref={mergeHostRef}
              className="codemirror-host"
              data-testid="codemirror-diff-host"
              aria-label={`Diff CodeMirror de ${diff.totalLines.toLocaleString("fr-FR")} ligne${diff.totalLines > 1 ? "s" : ""}`}
            />
          ) : diffErrorLabel ? (
            <div className="space-error-box" role="alert" data-testid="diff-error-state">
              <span>{diffErrorLabel}</span>
            </div>
          ) : (
            <p className="space-empty-note" role="status" data-testid="diff-empty-state">
              {diffEmptyLabel}
            </p>
          )}
        </section>
      ) : null}

      {mode !== "diff" ? (
        <section className="panel-card" aria-labelledby={reportTitleId}>
          <div className="panel-header">
            <div>
              <h2 id={reportTitleId} className="panel-title">
                Lecture du rapport
              </h2>
              {reportAst ? (
                <details className="space-mt-2">
                  <summary>Détails techniques</summary>
                  <p className="mono">
                    Nœuds : {reportAst.total_nodes} · HTML bloqué :{" "}
                    {reportAst.blocked_raw_html_count} · URLs bloquées :{" "}
                    {reportAst.blocked_url_count}
                  </p>
                </details>
              ) : null}
            </div>
            {reportAst ? (
              reportAst.truncated ? (
                <span className="badge badge-attention">Contenu tronqué au plafond</span>
              ) : null
            ) : reportErrorLabel ? (
              <span className="badge badge-danger">Erreur</span>
            ) : null}
          </div>
          {reportAst ? (
            <div className="markdown-ast-view" data-testid="markdown-ast-report">
              {renderBlockNodes(reportAst.blocks, "report")}
            </div>
          ) : reportErrorLabel ? (
            <div className="space-error-box" role="alert" data-testid="report-error-state">
              <span>{reportErrorLabel}</span>
            </div>
          ) : (
            <p className="space-empty-note" role="status" data-testid="report-empty-state">
              {reportEmptyLabel}
            </p>
          )}
        </section>
      ) : null}
    </div>
  );
}
