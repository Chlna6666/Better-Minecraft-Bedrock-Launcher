"""Regression checks against the actual headless GPUI executable, not hand-written XML."""
import argparse
from pathlib import Path
import subprocess
import xml.etree.ElementTree as ET

SVG = "{http://www.w3.org/2000/svg}"
def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("binary", type=Path)
    args = p.parse_args()
    def run(stage):
        return subprocess.check_output([str(args.binary.resolve()), stage])
    def group(root, name):
        return next(n for n in root.iter(SVG+"g") if n.get("data-id") == name)
    def rect(node, color):
        return next(n for n in node.iter(SVG+"rect") if n.get("fill") == color)
    widths = []
    for stage in ["before", "clicked", "mid", "end", "redacted"]:
        data = run(stage)
        assert data == run(stage), f"{stage}: nondeterministic SVG"
        root = ET.fromstring(data)
        assert root.tag == SVG+"svg" and root.get("viewBox") == "0 0 360 176"
        ids = [n.get("id") for n in root.iter() if n.get("id") is not None]
        assert len(ids) == len(set(ids)), "duplicate document IDs"
        assert not any(n.tag in {SVG+"script",SVG+"foreignObject",SVG+"image"} for n in root.iter())
        assert not any("href" in a for n in root.iter() for a in n.attrib)
        hits = root.find(".//*[@id='hitboxes']")
        assert hits is not None and len(hits) > 0
        if stage == "redacted":
            assert all(n.get("data-id") is None for n in root.iter())
            assert not list(root.iter(SVG+"text"))
            continue
        card = group(group(root,"page"),"card")
        button = group(card,"toggle")
        assert ("Click <&>" if stage=="before" else "Clicked <&>") in "".join(button.itertext())
        track = group(card, "track")
        bar = rect(group(track, "progress"), "#26a17b")
        clip_id = bar.attrib["clip-path"].removeprefix("url(#").removesuffix(")")
        clip = root.find(f".//{SVG}clipPath[@id='{clip_id}']/{SVG}rect")
        assert clip is not None and float(clip.get("width")) == 166.0
        widths.append(float(bar.get("width")))
        x,y,w,h=map(float, button.get("data-bounds").split())
        assert any(float(n.get("x")) <= x+w/2 < float(n.get("x"))+float(n.get("width")) and
                   float(n.get("y")) <= y+h/2 < float(n.get("y"))+float(n.get("height")) for n in hits)
    assert widths == [18., 18., 161.5, 182.], widths
    print("5 SVG states passed: deterministic, hierarchy, XML escaping/redaction, click hit testing, clip and animation.")
if __name__ == "__main__":
    main()
