import unittest

from board import label_strip


class BoardTests(unittest.TestCase):
    def test_completed_cards_do_not_count_towards_limit(self):
        cards = [("done", True), ("Печать", False), ("Proof", False)]
        self.assertEqual(label_strip(cards, 1), "Печать")

    def test_order_and_separator(self):
        self.assertEqual(label_strip([("one", False), ("two", False)]), "one · two")

    def test_zero_limit_shows_empty_view(self):
        self.assertEqual(label_strip([("one", False)], 0), "No open tasks")

    def test_negative_limit_is_not_a_slice(self):
        with self.assertRaises(ValueError):
            label_strip([("one", False)], -1)


if __name__ == "__main__":
    unittest.main()
