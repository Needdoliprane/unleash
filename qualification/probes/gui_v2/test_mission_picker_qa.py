"""Regression oracle rejects positional/homonymous/ambiguous mission choices."""
import unittest
from mission_picker_qa import require_exact_option


class ExactMissionOption(unittest.TestCase):
    def test_selects_exact_identity_in_each_catalogue_position(self):
        for size in (1, 3, 10, 100):
            options = [{"key": f"mission-{index:03}", "text": "Mission identique"}
                       for index in range(size)]
            for index in range(size):
                with self.subTest(size=size, index=index):
                    expected = options[index]
                    self.assertIs(require_exact_option(options, expected["key"]), expected)
                    self.assertIs(require_exact_option(list(reversed(options)), expected["key"]), expected)

    def test_does_not_confuse_shared_prefix_or_label_with_identity(self):
        options = [{"key": "mission-001-extra", "text": "mission-001"},
                   {"key": "mission-001", "text": "Nom identique"}]
        self.assertIs(require_exact_option(options, "mission-001"), options[1])

    def test_missing_identity_is_refused_before_any_choice(self):
        with self.assertRaises(AssertionError):
            require_exact_option([{"key": "other", "text": "target"}], "target")

    def test_duplicate_identity_is_refused_before_any_choice(self):
        with self.assertRaises(AssertionError):
            require_exact_option([{"key": "same"}, {"key": "same"}], "same")


if __name__ == "__main__":
    unittest.main()
