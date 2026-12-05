"""Exercise the maintained report selector in Chromium with one or more snapshots."""

import unittest

from playwright.sync_api import sync_playwright

from browser_runtime import close_browser
from journey_profiles_reports import select_report_choice


class ReportChoiceTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.playwright = sync_playwright().start()
        cls.browser = cls.playwright.chromium.launch(
            channel="chrome", args=["--disable-background-networking", "--no-first-run"])

    @classmethod
    def tearDownClass(cls):
        try:
            cleanup = close_browser(cls.browser)
            if cleanup.get("status") != "closed" or not cleanup.get("os_process_absent"):
                raise AssertionError(cleanup)
        finally:
            cls.playwright.stop()

    def check_choices(self, count):
        ids = [f"00000000-0000-4000-8000-{index + 1:012d}" for index in range(count)]
        references = ["#" + value[-12:] for value in ids]
        field = (f'<input role="combobox" aria-label="Rechercher un rapport" '
                 f'value="{references[0]}">') if count > 1 else ""
        buttons = "".join(
            f'<button aria-pressed="{str(index == 0).lower()}" data-ref="{reference}">'
            f'Rapport même titre même seconde · {reference}</button>'
            for index, reference in enumerate(references))
        page = self.browser.new_page()
        try:
            page.set_content('<section aria-label="Rapports disponibles">' + field + buttons +
                '</section><script>window.selections=[];'
                'for(const button of document.querySelectorAll("button")) {'
                'button.onclick=()=>{window.selections.push(button.dataset.ref);'
                'for(const row of document.querySelectorAll("button"))'
                'row.setAttribute("aria-pressed",String(row===button));'
                'const input=document.querySelector("input");'
                'if(input)input.value=button.dataset.ref;};}</script>')
            observed = select_report_choice(page, ids[-1])
            self.assertEqual(observed["report_id"], ids[-1])
            self.assertEqual(observed["search_available"], count > 1)
            self.assertEqual(page.evaluate("window.selections"),
                             [references[-1]] if count > 1 else [])
            selected = page.get_by_role("button", pressed=True)
            self.assertEqual(selected.count(), 1)
            self.assertEqual(selected.get_attribute("data-ref"), references[-1])
        finally:
            page.close()

    def test_one_report_without_search(self):
        self.check_choices(1)

    def test_two_reports_select_second_through_real_click(self):
        self.check_choices(2)

    def test_three_reports_select_last_through_real_click(self):
        self.check_choices(3)


if __name__ == "__main__":
    unittest.main(verbosity=2)
