"""Recipe helpers tested against explicit synthetic DOM, never daemon data."""
import unittest
from playwright.sync_api import sync_playwright
from journey_agents import reveal_agent
from browser_runtime import close_browser

TARGET = "00000000-0000-4000-8000-000000000005"
OTHER = "00000000-0000-4000-8000-000000000001"

class AgentsFocusTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.playwright = sync_playwright().start()
        cls.browser = cls.playwright.chromium.launch(channel="chrome")

    @classmethod
    def tearDownClass(cls):
        cleanup = close_browser(cls.browser)
        cls.playwright.stop()
        if cleanup.get("status") != "closed" or not cleanup.get("os_process_absent"):
            raise AssertionError("Owned browser cleanup failed: " + str(cleanup))

    def setUp(self):
        self.page = self.browser.new_page()

    def tearDown(self):
        self.page.close()

    def test_small_catalogue_without_search_focuses_visible_node(self):
        self.page.set_content(f'<button data-agent-id="{OTHER}">One</button><button data-agent-id="{TARGET}">Three</button>')
        reveal_agent(self.page, TARGET)
        self.assertEqual(self.page.locator(":focus").get_attribute("data-agent-id"), TARGET)
        self.assertEqual(self.page.get_by_role("combobox").count(), 0)

    def test_hidden_fifth_agent_uses_exact_option_not_first_suggestion(self):
        self.page.set_content(f'''<label>Rechercher un agent<input role="combobox"></label>
            <div role="listbox">
              <button role="option" data-key="{OTHER}">Other first suggestion</button>
              <button role="option" data-key="{TARGET}">Target fifth agent</button>
            </div>
            <button data-agent-id="{OTHER}">First visible agent</button>
            <button data-agent-id="{TARGET}" hidden>Fifth hidden agent</button>''')
        self.page.evaluate("""() => {
            for (const option of document.querySelectorAll('[role="option"]')) {
                option.onclick = () => {
                    window.selected = option.dataset.key;
                    for (const node of document.querySelectorAll('[data-agent-id]')) {
                        if (node.dataset.agentId === option.dataset.key) node.hidden = false;
                    }
                };
            }
        }""")
        self.assertFalse(self.page.locator(f'[data-agent-id="{TARGET}"]').is_visible())
        self.assertEqual(self.page.get_by_role("option").first.get_attribute("data-key"), OTHER)
        reveal_agent(self.page, TARGET)
        self.assertEqual(self.page.evaluate("window.selected"), TARGET)
        self.assertEqual(self.page.locator(":focus").get_attribute("data-agent-id"), TARGET)
        self.assertTrue(self.page.locator(f'[data-agent-id="{TARGET}"]').is_visible())

if __name__ == "__main__":
    unittest.main(verbosity=2)
