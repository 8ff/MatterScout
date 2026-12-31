"""Capture the documentation images from the offline fixtures in TESTING.md."""

import argparse
from pathlib import Path

from playwright.sync_api import sync_playwright


ROOT = Path(__file__).resolve().parents[1]
SAMPLES = ROOT / "target/dashboard-samples"
IMAGES = ROOT / "docs/images"

# Destination, sample, desktop width in CSS pixels and last complete section.
VIEWS = (
    ("dashboard", "home", 1280, ".inventory"),
    ("mesh", "mesh-moved", 1184, ".radio"),
    ("rules", "choose-action", 768, "article.rule"),
    ("support", "support-report", 1024, ".report-page article"),
)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--chromium", help="Optional path to an installed Chromium")
    args = parser.parse_args()
    if not all((SAMPLES / f"{sample}.html").is_file() for _, sample, _, _ in VIEWS):
        parser.error(
            "Generate fixtures with "
            "MATTER_GW_SAMPLE_PAGES=1 cargo test --locked dashboard_samples"
        )

    IMAGES.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=args.chromium)
        page = browser.new_page(
            java_script_enabled=False,
            offline=True,
            reduced_motion="reduce",
            device_scale_factor=1.5,
            color_scheme="dark",
        )
        page.route("**/*", lambda route: route.abort())
        for name, sample, width, selector in VIEWS:
            page.set_viewport_size({"width": width, "height": 1400})
            source = SAMPLES / f"{sample}.html"
            page.set_content(source.read_text(encoding="utf-8"))
            if page.locator('input[name="csrf"]:not([value="demo"])').count():
                parser.error(f"{sample} does not use the demo form token")
            box = page.locator(selector).bounding_box()
            if not box:
                parser.error(f"Missing {selector} in {sample}")
            # Match the space above the first panel without showing the next heading.
            height = round(box["y"] + box["height"]) + 22
            path = IMAGES / f"{name}.png"
            clip = {"x": 0, "y": 0, "width": width, "height": height}
            page.screenshot(path=path, clip=clip)
            print(f"{path.relative_to(ROOT)} ({path.stat().st_size // 1024} KiB)")
        browser.close()


if __name__ == "__main__":
    main()
