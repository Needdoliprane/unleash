"""Verify the workflow inspector layout with the renderer's styles in Chromium."""

import hashlib
import json
from pathlib import Path
import unittest

from playwright.sync_api import sync_playwright

from browser_runtime import close_browser


RENDERER = Path(__file__).resolve().parents[3] / "apps/gui-renderer/src"
STYLES = ("styles/tokens.css", "styles/app.css", "components/workflows/workflowGraph.css")

# The 1073 px canvas at viewport 1440 gives the inspector its observed width of 279 px.
MARKUP = """
<main class="workflow-run-detail" style="inline-size:min(100%,1073px)">
  <dl aria-label="Informations techniques"><dt>Révision</dt><dd>19</dd></dl>
  <section class="workflow-graph">
    <div class="workflow-graph-layout" data-inspecting="true">
      <div class="workflow-graph-canvas"></div>
      <aside class="workflow-graph-inspector" aria-label="Détail du graphe">
        <div><h5>Activité observée</h5><dl class="workflow-graph-values">
          <div><dt>Instances</dt><dd>0</dd></div>
          <div><dt>Traitements</dt><dd>1</dd></div>
          <div><dt>Actions</dt><dd>1</dd></div>
        </dl></div>
        <div><h5>Entrées</h5><dl class="workflow-graph-values">
          <div><dt>focus_terms</dt><dd>valider, simuler, flux, local</dd></div>
          <div><dt>input_payload</dt><dd>Échantillon local</dd></div>
        </dl></div>
      </aside>
    </div>
  </section>
</main>
"""

MEASURE = r"""() => ({
  rootFont: getComputedStyle(document.documentElement).fontSize,
  panelWidth: document.querySelector('aside').getBoundingClientRect().width,
  graphColumns: [...document.querySelectorAll('.workflow-graph-values')]
    .map(dl => getComputedStyle(dl).gridTemplateColumns.split(/\s+/)),
  technicalColumns: getComputedStyle(document.querySelector('[aria-label="Informations techniques"]'))
    .gridTemplateColumns.split(/\s+/),
  labelLines: Object.fromEntries([...document.querySelectorAll('aside dt')].map(label => {
    const text = document.createRange();
    text.selectNodeContents(label);
    return [label.textContent, text.getClientRects().length];
  })),
  overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
})"""


class WorkflowGraphInspectorTest(unittest.TestCase):
    def test_graph_labels_keep_the_width_of_the_inspector(self):
        source = {path: (RENDERER / path).read_bytes() for path in STYLES}
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(
                channel="chrome", args=["--disable-background-networking", "--no-first-run"],
            )
            try:
                print(json.dumps({"chromium": browser.version, "css_sha256": {
                    path: hashlib.sha256(css).hexdigest() for path, css in source.items()
                }}))
                for width, scale in ((1440, 100), (1440, 200), (320, 200)):
                    with self.subTest(width=width, scale=scale):
                        page = browser.new_page(viewport={"width": width, "height": 1000})
                        try:
                            page.set_content(MARKUP)
                            page.locator("html").evaluate("(root, scale) => root.dataset.uiScale = scale", str(scale))
                            for css in source.values():
                                page.add_style_tag(content=css.decode())
                            metrics = page.evaluate(MEASURE)
                            print(json.dumps({"width": width, "scale": scale, **metrics}))
                            self.assertEqual(metrics["rootFont"], "16px" if scale == 100 else "32px")
                            self.assertEqual([len(columns) for columns in metrics["graphColumns"]], [1, 1])
                            self.assertEqual(metrics["labelLines"]["Traitements"], 1)
                            self.assertEqual(metrics["labelLines"]["input_payload"], 1)
                            self.assertEqual(len(metrics["technicalColumns"]), 2 if width == 1440 else 1)
                            self.assertLessEqual(metrics["overflow"], 0)
                        finally:
                            page.close()
            finally:
                cleanup = close_browser(browser)
                self.assertEqual(cleanup.get("status"), "closed", cleanup)
                self.assertTrue(cleanup.get("os_process_absent"), cleanup)
