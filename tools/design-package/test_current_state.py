# SPDX-License-Identifier: Apache-2.0
"""Liens de la vue des travaux, rebasés depuis les fiches recopiées."""

from unittest import TestCase

import current_state


class RebaseLinksTests(TestCase):
    BASE = "goals/g0003-m2"

    def test_journal_anchor_is_rebased_under_the_goal(self):
        self.assertEqual(
            current_state.rebase_links("[Journal](journal.md#x)", self.BASE),
            "[Journal](goals/g0003-m2/journal.md#x)",
        )

    def test_parent_relative_link_leaves_the_goal_directory(self):
        self.assertEqual(
            current_state.rebase_links("[Décision](../g0000-v1/goal.md#y)", self.BASE),
            "[Décision](goals/g0000-v1/goal.md#y)",
        )

    def test_bare_anchor_targets_the_goal_sheet(self):
        self.assertEqual(
            current_state.rebase_links("[Voir](#retex)", self.BASE),
            "[Voir](goals/g0003-m2/goal.md#retex)",
        )

    def test_repository_root_link_is_rebased_from_the_view(self):
        self.assertEqual(
            current_state.rebase_links("[Rapport](../../../../qualification/m1/exit.md)", self.BASE),
            "[Rapport](../../qualification/m1/exit.md)",
        )

    def test_external_and_absolute_links_are_unchanged(self):
        for target in ("https://example.invalid/a#b", "mailto:a@b.invalid", "/absolute/path"):
            with self.subTest(target=target):
                self.assertEqual(
                    current_state.rebase_links(f"[L]({target})", self.BASE),
                    f"[L]({target})",
                )

    def test_links_inside_a_table_row_are_all_rebased(self):
        row = "| a | [Un](journal.md#un) | [Deux](../g0000-v1/journal.md#deux) | https://example.invalid |"
        self.assertEqual(
            current_state.rebase_links(row, self.BASE),
            "| a | [Un](goals/g0003-m2/journal.md#un) |"
            " [Deux](goals/g0000-v1/journal.md#deux) | https://example.invalid |",
        )
