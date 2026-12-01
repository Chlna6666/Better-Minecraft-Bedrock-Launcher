import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ui"))
from frame_scaling_stats import paired_publication


def fixture():
    rows = []
    for scale in (5, 30, 120):
        for scenario, draw in (
            ("qualified-full-frame", [1, 100, 1, 1]),
            ("first-boundary-after-full-frame", [100, 1, 1, 1]),
        ):
            rows.append({
                "scenario": scenario, "scale": scale, "mode": "latency",
                "samples": 4, "draw_ns": draw, "dispatch_ns": [1, 2, 3, 4],
                "captured_rows": [scale + 1] * 4,
            })
    return rows


class PairedPublicationTests(unittest.TestCase):
    def test_pairs_before_percentiles(self):
        rows = paired_publication(fixture())
        self.assertEqual(len(rows), 3)
        for row in rows:
            self.assertEqual(row["draw_ns"], [101, 101, 2, 2])
            self.assertEqual(row["p50_ns"], 2)
            self.assertEqual(row["p99_ns"], 101)
            self.assertEqual(row["max_ns"], 101)
            self.assertEqual(row["dispatch_ns"], [2, 4, 6, 8])
            self.assertEqual(row["captured_rows"], [(row["scale"] + 1,) * 2] * 4)

    def test_rejects_incomplete_samples(self):
        rows = fixture()
        rows[0]["draw_ns"].pop()
        with self.assertRaises(ValueError):
            paired_publication(rows)

    def test_rejects_profiled_latency(self):
        rows = fixture()
        rows[0]["mode"] = "allocation"
        with self.assertRaises(ValueError):
            paired_publication(rows)


if __name__ == "__main__":
    unittest.main()
