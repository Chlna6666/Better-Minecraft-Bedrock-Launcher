"""Derived metrics from paired frame scaling samples (never sum percentiles)."""


def paired_publication(rows):
    """Return the two-draw cost of admission plus its first boundary."""
    by_key = {(row["scenario"], row["scale"]): row for row in rows}
    derived = []
    for scale in (5, 30, 120):
        full = by_key[("qualified-full-frame", scale)]
        cold = by_key[("first-boundary-after-full-frame", scale)]
        if full["mode"] != "latency" or cold["mode"] != "latency":
            raise ValueError("paired latency requires unprofiled draws")
        count = full["samples"]
        if count <= 0 or cold["samples"] != count or any(
            len(row[field]) != count
            for row in (full, cold)
            for field in ("draw_ns", "dispatch_ns", "captured_rows")
        ):
            raise ValueError("paired publication samples are incomplete")
        draw = [a + b for a, b in zip(full["draw_ns"], cold["draw_ns"], strict=True)]
        dispatch = [a + b for a, b in zip(full["dispatch_ns"], cold["dispatch_ns"], strict=True)]
        ordered = sorted(draw)
        derived.append({
            "scenario": "qualified-plus-first-boundary",
            "scale": scale,
            "mode": "latency",
            "samples": count,
            "draw_ns": draw,
            "dispatch_ns": dispatch,
            "captured_rows": list(zip(full["captured_rows"], cold["captured_rows"], strict=True)),
            "p50_ns": ordered[(count * 50 + 99) // 100 - 1],
            "p95_ns": ordered[(count * 95 + 99) // 100 - 1],
            "p99_ns": ordered[(count * 99 + 99) // 100 - 1],
            "max_ns": ordered[-1],
        })
    return derived
