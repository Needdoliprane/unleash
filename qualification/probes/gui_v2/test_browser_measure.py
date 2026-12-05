"""Self-tests for the evidence collector, using explicitly synthetic DOM only."""
import unittest

from playwright.sync_api import sync_playwright

from browser_measure import measure
from browser_runtime import close_browser


class BrowserMeasureTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.playwright=sync_playwright().start()
        cls.browser=cls.playwright.chromium.launch(channel="chrome")

    @classmethod
    def tearDownClass(cls):
        cleanup=close_browser(cls.browser)
        if cleanup.get("status") not in ("closed", "already_disconnected"):
            raise AssertionError(cleanup)
        cls.playwright.stop()

    def setUp(self):
        self.page=self.browser.new_page()

    def tearDown(self):
        self.page.close()

    def test_closed_details_retained_layout_is_excluded_then_open_is_measured(self):
        self.page.set_content('''<style>body{background:#111;color:#fff}
            details div{color:#111}</style><main><details>
            <summary>Visible summary</summary><div>Hidden contrast failure</div>
            </details></main>''')
        closed=measure(self.page)
        self.assertEqual(closed["contrastFailures"],[])
        self.assertEqual(closed["contrastSamples"],1)
        self.page.locator("summary").click()
        opened=measure(self.page)
        self.assertEqual(len(opened["contrastFailures"]),1)
        self.assertEqual(opened["contrastFailures"][0]["name"],"Hidden contrast failure")
        self.assertEqual(opened["contrastFailures"][0]["ratio"],1)

    def test_nested_closed_details_summary_is_hidden_by_outer_details(self):
        self.page.set_content('''<style>body{background:#111;color:#fff}
            .bad{color:#111}</style><main><details><summary>Visible summary</summary>
            <details><summary class="bad">Hidden nested summary</summary></details>
            </details></main>''')
        closed=measure(self.page)
        self.assertEqual(closed["contrastSamples"],1)
        self.assertEqual(closed["contrastFailures"],[])

    def test_visible_text_fails_and_disabled_text_is_exempt(self):
        self.page.set_content('''<style>body{background:white;color:black}
            button{background:white;color:#aaa}</style><main><button>Enabled</button>
            <button disabled>Disabled</button></main>''')
        result=measure(self.page)
        self.assertEqual([row["name"] for row in result["contrastFailures"]],["Enabled"])

    def test_graphical_paint_and_keyboard_focus_are_recorded(self):
        self.page.set_content('''<style>body{background:white;color:black}
            button:focus-visible{outline:2px solid #000;outline-offset:3px}</style>
            <main><button>Focus target</button><svg role="img" aria-label="State graphic"
            width="30" height="30"><circle cx="15" cy="15" r="10" fill="#000"/></svg></main>''')
        self.page.keyboard.press("Tab")
        result=measure(self.page)
        self.assertEqual(result["focusIndicator"]["outlineContrastAgainstParent"],21)
        self.assertTrue(result["focusIndicator"]["focusVisible"])
        graphic=next(row for row in result["graphicalSamples"] if row["name"]=="State graphic")
        self.assertEqual(graphic["ratio"],21)
        self.assertFalse(graphic["decorative"])

    def test_visible_aria_hidden_svg_and_low_contrast_nodes_lines_are_sampled(self):
        self.page.set_content('''<style>body{background:#fff;color:#000}
            button:focus-visible{outline:2px solid #eee;outline-offset:3px}</style>
            <main><button>Low contrast focus</button>
            <svg aria-hidden="true" width="40" height="40"><path d="M2 2L30 30" stroke="#000"/></svg>
            <svg aria-label="Graph" width="100" height="60">
            <rect x="1" y="1" width="25" height="25" fill="#eee"/>
            <line x1="2" y1="40" x2="80" y2="40" stroke="#eee" stroke-width="2"/>
            <circle cx="70" cy="15" r="10" fill="#000" fill-opacity="0.2"/>
            </svg></main>''')
        self.page.keyboard.press("Tab")
        result=measure(self.page)
        self.assertEqual(result["svgPaintElements"],4)
        self.assertGreater(len(result["graphicalSamples"]),0)
        decorative=[r for r in result["graphicalSamples"] if r["decorative"]]
        self.assertTrue(any(r["property"]=="stroke" and r["ratio"]==21 for r in decorative))
        graph=[r for r in result["graphicalSamples"] if r["name"]=="Graph"]
        self.assertTrue(any(r["property"]=="stroke" and r["ratio"]<3 for r in graph))
        self.assertTrue(any(r["foreground"][3]==0.2 and r["ratio"]<3 for r in graph))
        self.assertTrue(result["focusIndicator"]["focusVisible"])
        self.assertLess(result["focusIndicator"]["outlineContrastAgainstParent"],3)

    def test_svg_text_uses_rendered_fill_instead_of_inherited_colour(self):
        self.page.set_content('''<style>body{background:white;color:black}</style>
            <main><svg width="200" height="50"><text x="0" y="30" fill="#aaa">
            Low contrast SVG text</text></svg></main>''')
        result=measure(self.page)
        self.assertEqual(len(result["contrastFailures"]),1)
        self.assertEqual(result["contrastFailures"][0]["name"],"Low contrast SVG text")
        self.assertEqual(result["contrastFailures"][0]["foreground"],[170,170,170,1])


if __name__=="__main__":
    unittest.main()
