"""Render only the fictional dashboard samples. See TESTING.md for setup."""

import argparse
import json
from pathlib import Path

from playwright.sync_api import sync_playwright


SAMPLES = Path(__file__).resolve().parents[1] / "target/dashboard-samples"
WIDTHS = (320, 360, 375, 390, 414, 480, 544, 560, 561, 672, 689, 736, 737,
          768, 832, 900, 912, 1024, 1041, 1120, 1169, 1233, 1280, 1440, 1920)

# Page scripts stay disabled. The test driver measures the rendered boxes.
# Radio tables and other intentionally scrollable regions can be wider.
MEASURE = r"""() => {
    const problems = [];
    const scheme = document.documentElement.dataset.theme === "solarized" ? "light" : "dark";
    if (getComputedStyle(document.documentElement).colorScheme !== scheme ||
        document.querySelector('meta[name="color-scheme"]')?.content !== scheme)
        problems.push("unexpected color scheme");
    if (document.documentElement.scrollWidth > innerWidth + 1)
        problems.push("page overflow");
    for (const bar of document.querySelectorAll(".bar, nav[aria-label=Gateway]"))
        if (bar.scrollWidth > bar.clientWidth + 3)
            problems.push("navigation overflow");
    const ids = new Set();
    for (const e of document.querySelectorAll("[id]")) {
        if (ids.has(e.id)) problems.push("duplicate id " + e.id);
        ids.add(e.id);
    }
    for (const e of document.querySelectorAll('a[href^="#"]'))
        if (e.hash && !ids.has(e.hash.slice(1))) problems.push("missing " + e.hash);
    // A card can fit inside the viewport even if a wrapped timer covers its actions.
    for (const card of document.querySelectorAll(".device")) {
        const top = card.querySelector(".top").getBoundingClientRect();
        const foot = card.querySelector(".foot").getBoundingClientRect();
        for (const item of card.querySelectorAll(".metrics > *")) {
            const r = item.getBoundingClientRect();
            if (r.top < top.bottom || r.bottom > foot.top)
                problems.push(item.className + " overlaps card header or footer");
        }
    }
    // The map has one grid for the whole mesh. SVG paths must hit the
    // centres of their own radios at both ends, including on wrapped rows.
    const plot = document.querySelector(".mesh-plot .canvas");
    if (plot) {
        const stations = [...plot.querySelectorAll(".station")];
        const center = e => {
            const r = e.querySelector(".radio-icon").getBoundingClientRect();
            return [r.x + r.width / 2, r.y + r.height / 2];
        };
        const hubs = stations.map(center);
        const labels = [...plot.querySelectorAll(".point-label,.bridge .quality,.bridge .rssi")]
            .map(e => e.getBoundingClientRect());
        const dots = [...plot.querySelectorAll(".radio-icon")].map(e => e.getBoundingClientRect());
        const frame = plot.closest(".mesh-plot").getBoundingClientRect();
        const boxes = [...labels, ...dots];
        for (const [i, r] of boxes.entries()) {
            if (r.left < frame.left || r.right > frame.right || r.top < frame.top || r.bottom > frame.bottom)
                problems.push("radio cropped");
            if (boxes.slice(i+1).some(b => r.left+1 < b.right && b.left+1 < r.right &&
                    r.top+1 < b.bottom && b.top+1 < r.bottom))
                problems.push("radio label or icon overlaps another");
        }
        const deviceLinks = [...plot.querySelectorAll('a[href^="/device/"]')].map(a => a.getAttribute("href"));
        if (new Set(deviceLinks).size !== deviceLinks.length)
            problems.push("duplicate mesh device");
        const links = plot.querySelectorAll(".join,.spoke");
        if (links.length !== document.querySelectorAll(".table-box tbody tr").length)
            problems.push("mesh and radio table disagree");
        const distance = (a,b) => Math.hypot(a[0]-b[0], a[1]-b[1]);
        for (const link of links) {
            const join = link.classList.contains("join");
            const visible = [...link.querySelectorAll("path")].filter(p => p.getClientRects().length);
            if (!join && !visible.length) continue; // CSS branches in the vertical tree.
            if (visible.length !== 1) {
                problems.push("missing or doubled router link");
                continue;
            }
            const path = visible[0], length = path.getTotalLength(), matrix = path.getScreenCTM();
            const pos = t => {
                const p = path.getPointAtLength(t*length).matrixTransform(matrix);
                return [p.x, p.y];
            };
            const start = join ? hubs[+link.getAttribute("class").match(/from-(\d+)/)[1]]
                : hubs[stations.indexOf(link.closest(".station"))];
            const end = join ? hubs[+link.getAttribute("class").match(/to-(\d+)/)[1]]
                : center(link.closest(".child"));
            if (distance(pos(0), start) > 2 || distance(pos(1), end) > 2)
                problems.push("misaligned radio link");
            for (let i = 1; i < 50; i++) {
                const [x, y] = pos(i/50);
                if (labels.some(r => x > r.left && x < r.right && y > r.top && y < r.bottom)) {
                    problems.push("radio link crosses a label");
                    break;
                }
            }
        }
    }
    // Text sits on solid surfaces. Check actual computed colors and sizes,
    // including small labels inherited from a device or a media query.
    const luminance = color => {
        const linear = color.match(/\d+/g).slice(0, 3).map(x => {
            const c = Number(x) / 255;
            return c <= .04045 ? c / 12.92 : ((c + .055) / 1.055) ** 2.4;
        });
        return .2126 * linear[0] + .7152 * linear[1] + .0722 * linear[2];
    };
    const pairs = new Set();
    const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
    while (walker.nextNode()) {
        const e = walker.currentNode.parentElement;
        if (!walker.currentNode.textContent.trim() || !e.getClientRects().length ||
            e.closest("svg, .sr, .skip")) continue;
        const style = getComputedStyle(e);
        if (parseFloat(style.fontSize) < 14)
            problems.push(e.tagName + " text too small at " + style.fontSize);
        let bg = style.backgroundColor;
        for (let p = e.parentElement; p && bg === "rgba(0, 0, 0, 0)"; p = p.parentElement)
            bg = getComputedStyle(p).backgroundColor;
        const pair = style.color + " on " + bg;
        if (pairs.has(pair)) continue;
        pairs.add(pair);
        const a = luminance(style.color), b = luminance(bg);
        if ((Math.max(a,b) + .05) / (Math.min(a,b) + .05) < 7)
            problems.push("low contrast " + pair);
    }
    // Inspect each line of a wrapped link separately. A single bounding box
    // includes whitespace that can legitimately contain another link.
    const targets = [];
    for (const e of document.querySelectorAll("a[href],button,summary,textarea,input,select")) {
        if (e.matches(".skip,.sr") || !e.checkVisibility()) continue;
        for (const r of e.getClientRects()) {
            if (r.width < 1 || r.height < 1) continue;
            for (const [other, box] of targets) {
                if (e !== other && !other.contains(e) && !e.contains(other) &&
                    r.left + 1 < box.right && box.left + 1 < r.right &&
                    r.top + 1 < box.bottom && box.top + 1 < r.bottom)
                    problems.push(e.tagName + "." + e.className + " overlaps " +
                                  other.tagName + "." + other.className);
            }
            targets.push([e, r]);
        }
    }
    for (const box of document.querySelectorAll(".backup-form label.ack")) {
        if (!box.getClientRects().length) continue;
        const mark = box.querySelector("input[type=checkbox],input[type=radio]").getBoundingClientRect();
        const label = box.querySelector("span")?.getBoundingClientRect();
        if (box.clientHeight < 44 || mark.width > 32 || !label || label.width < box.clientWidth * .6 ||
            label.right > box.getBoundingClientRect().right + 1)
            problems.push("confirmation text clipped");
    }
    // Fixed labels should fit. Device names and readings can wrap naturally.
    for (const label of document.querySelectorAll(".climate .metric small, .palette-title")) {
        for (const node of label.childNodes) {
            if (node.nodeType !== Node.TEXT_NODE) continue;
            for (const word of node.data.matchAll(/\S+/g)) {
                const range = new Range();
                range.setStart(node, word.index);
                range.setEnd(node, word.index + word[0].length);
                if (range.getClientRects().length > 1)
                    problems.push("split label: " + word[0]);
            }
        }
    }
    for (const e of document.querySelectorAll(
        "a,button,textarea,summary,input,select,h1,h2,h3,.status,.metric,article"
    )) {
        const r = e.getBoundingClientRect();
        if (!r.width || !r.height || e.closest('.scroll,[role="region"]')) continue;
        if (e.closest('details:not([open])') && !e.matches('summary')) continue;
        const label = e.tagName + "." + e.className;
        if (r.left < -1 || r.right > innerWidth + 1)
            problems.push(label + " offscreen");
        if (e.matches("button,textarea,input,summary,.status") && e.clientWidth &&
            e.scrollWidth > e.clientWidth + 3) problems.push(label + " clipped");
        if (e.matches("textarea") && e.scrollHeight > e.clientHeight + 4)
            problems.push("default JSON clipped");
    }
    return problems;
}"""


def check_rule_editor(page):
    """Check the intermediate states a click exposes before opening other panels."""
    card = page.locator(".rule.saved").first
    edit = card.locator(".rule-code > summary")
    remove = card.locator(".remove > summary")
    confirm = card.get_by_role("button", name="Confirm removal")
    editor = card.get_by_role("textbox", name="Rule JSON")
    edit.click()
    issues = page.evaluate(MEASURE)
    if not editor.is_visible() or not remove.is_visible() or confirm.is_visible():
        return issues + ["Edit rule must show the JSON and keep confirmation closed"]
    saved = editor.input_value()
    if not {"when", "then"} <= json.loads(saved).keys():
        issues.append("missing saved rule")
    remove.click()
    issues.extend(page.evaluate(MEASURE))
    if not confirm.is_visible():
        issues.append("Remove rule did not show a confirmation")
    remove.press("Enter")
    if confirm.is_visible() or editor.input_value() != saved:
        issues.append("closing removal changed the editor")
    edit.press("Enter")
    if editor.is_visible():
        issues.append("editor did not close")
    return issues


def check_compact_layout(browser, samples):
    # A 320px screen at 125% zoom has 256 CSS pixels left for the navigation
    # and actions. Exercise that breakpoint even on a desktop CI worker.
    page = browser.new_page(java_script_enabled=False, offline=True, reduced_motion="reduce",
                            viewport={"width": 256, "height": 640})
    for name in ("home", "rules", "paused"):
        page.set_content(samples[name])
        issues = page.evaluate(MEASURE)
        if name != "home":
            issues.extend(check_rule_editor(page))
        assert not issues, (name, 256, issues[:5])
    page.close()


def check_palettes(browser, samples):
    """System light/dark mode alone doesn't change the selected dashboard theme."""
    page = browser.new_page(java_script_enabled=False, offline=True, reduced_motion="reduce",
                            viewport={"width": 768, "height": 1024})
    page.set_content(samples["settings"])
    themes = page.locator("button.swatch").evaluate_all("buttons => buttons.map(b => b.value)")
    assert len(set(themes)) == 5
    for name, html in samples.items():
        page.set_content(html)
        page.evaluate("() => { for (const el of document.querySelectorAll('details')) el.open = true }")
        for theme in themes:
            page.evaluate("""theme => {
                document.documentElement.dataset.theme = theme;
                document.querySelector('meta[name="color-scheme"]').content =
                    theme === 'solarized' ? 'light' : 'dark';
            }""", theme)
            issues = page.evaluate(MEASURE)
            assert not issues, (name, theme, issues[:5])
    page.close()


def check_support_download(browser, samples):
    """A support download must work locally under the dashboard CSP."""
    page = browser.new_page(java_script_enabled=False, offline=True, accept_downloads=True)
    policy = ("default-src 'none'; style-src 'nonce-fixture1'; "
              "base-uri 'none'; frame-ancestors 'none'; form-action 'self'")
    requested = []

    def serve_sample(route):
        requested.append(route.request.url)
        name = route.request.url.rsplit("/", 1)[-1]
        html = samples[name].replace("<style>", '<style nonce="fixture1">', 1)
        route.fulfill(body=html, content_type="text/html; charset=utf-8",
                      headers={"Content-Security-Policy": policy})

    page.route("**/*", serve_sample)
    for name, partial in (("support-report", False), ("support-partial", True)):
        url = f"http://fixture.invalid/{name}"
        requested.clear()
        # Firefox refuses navigation in offline mode before route.fulfill
        # can serve the fixture. Intercept all requests and keep the
        # download itself offline in every browser.
        page.context.set_offline(False)
        page.goto(url)
        page.context.set_offline(True)
        expected = page.locator(".report-page pre code").text_content()
        report = json.loads(expected)
        assert report["partial"] is partial
        summary = page.locator(".report-page h3 + p").inner_text()
        assert f'Vendor ID {report["vendor_id"]}' in summary
        assert f'product ID {report["product_id"]}' in summary
        assert page.locator(".report-features dt").all_text_contents() == [
            "Used by MatterScout", "Also advertised"]
        assert page.locator(".report-features dd").all_text_contents() == [
            "On/off", "Level control"]
        assert ("hardware_version" not in report) is partial
        caption = "1 endpoint · 3 server clusters" if partial else "2 endpoints · 4 server clusters"
        assert page.locator(".report-caption small").inner_text() == caption
        assert page.locator(".report-page .notice").count() == int(partial)
        with page.expect_download(timeout=5000) as download:
            page.get_by_role("link", name="Download JSON").click()
        file = download.value
        assert file.suggested_filename == "matterscout-device-report.json"
        assert file.path().read_bytes() == expected.encode("utf-8")
        assert requested == [url], "download made an extra request"
    page.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    engines = parser.add_mutually_exclusive_group()
    engines.add_argument("--chromium", help="Optional path to an installed Chromium")
    engines.add_argument("--browser", choices=("chromium", "firefox", "webkit"),
                         default="chromium", help="Playwright engine (default: chromium)")
    parser.add_argument("--widths", type=int, nargs="+", default=WIDTHS)
    parser.add_argument("--screenshots", type=Path, help="Write full-page PNGs here")
    args = parser.parse_args()
    samples = {f.stem: f.read_text(encoding="utf-8") for f in sorted(SAMPLES.glob("*.html"))}
    if not {"home", "rules", "mesh", "mesh-split", "mesh-many", "mesh-live",
            "mesh-paused", "pair", "events", "many-event-filters", "device", "settings", "invite-created",
            "support-report", "support-partial", "setup-usb", "setup-ready",
            "waiting-usb", "waiting-access", "waiting-tun", "waiting-multiple", "recovery",
            "install-sign-in", "install-choose", "install-import", "install-review", "install-finish",
            "gateway-health", "gateway-nearby", "gateway-stop", "gateway-update", "automatic-on", "automatic-off",
            "choose-action", "review-rule",
            "demo", "demo-setup", "demo-mesh", "demo-rules", "demo-device", "demo-settings"} <= samples.keys():
        parser.error("Generate the sample pages first. See TESTING.md.")
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)

    failures = 0
    with sync_playwright() as pw:
        browser = getattr(pw, args.browser).launch(executable_path=args.chromium)
        check_support_download(browser, samples)
        check_compact_layout(browser, samples)
        check_palettes(browser, samples)
        for theme in ("light", "dark"):
            page = browser.new_page(java_script_enabled=False, color_scheme=theme,
                                    reduced_motion="reduce", offline=True)
            page.route("**/*", lambda route: route.abort())
            for width in args.widths:
                page.set_viewport_size({"width": width, "height": 1100})
                for name, html in samples.items():
                    page.set_content(html)
                    issues = page.evaluate(MEASURE)
                    if page.locator("script, [onclick], [onchange], [oninput], iframe, link[rel=stylesheet]").count():
                        issues.append("unexpected markup")
                    if page.locator('select:not(.rule-choice select)').count():
                        issues.append("unexpected form selector")
                    if name in ("automatic-off", "automatic-on"):
                        access = page.locator('form[action="/gateway/listen"]')
                        if (access.count() != 1 or access.locator('input[type=radio]').count() != 2
                                or access.locator("input[name=listen]:checked").get_attribute("value") != "all"
                                or access.locator("input[name=port]").input_value() != "5580"):
                            issues.append("unexpected dashboard access defaults")
                    if name == "pair":
                        if page.locator('input[name="code"][type="password"]').count() != 1:
                            issues.append("unmasked pairing field")
                        for selector in (".setup-help > summary", ".setup-photo > summary"):
                            page.locator(selector).click()
                            issues.extend(page.evaluate(MEASURE))
                        photo = page.locator(".setup-photo button").bounding_box()
                        scan = page.locator('form[action="/pair/scan"] small').bounding_box()
                        if not photo or not scan or scan["y"] - photo["y"] - photo["height"] < 12:
                            issues.append("photo and scan controls run together")
                    if name == "setup-ready" and not page.locator('.usb-guide .primary[href$="#quick-install"]').count():
                        issues.append("detected radio must lead to installation")
                    if name in ("settings", "automatic-on", "automatic-off", "demo-settings"):
                        if not page.locator(".heading .summary:visible").filter(has_text="MatterScout v").count():
                            issues.append("missing running version")
                    if name == "install-choose":
                        for option in ("Start a new gateway", "Import backup"):
                            page.get_by_text(option, exact=True).click()
                            issues.extend(page.evaluate(MEASURE))
                            if page.locator(".setup-choice[open]").count() != 1:
                                issues.append("invalid setup selection")
                    if name == "install-review" and (
                        page.locator('form[action="/setup/restore"] input[name=confirm][required]').count() != 1
                        or page.locator('form[action="/setup/cancel"]').count() != 1
                    ):
                        issues.append("missing backup confirmation or cancel option")
                    if name in {"device", "remote", "climate", "paired-only", "on-demand"} and (
                        page.locator('form[action="/device/report"][method="post"] button:visible').count() != 1
                    ):
                        issues.append("missing device support report")
                    if name.startswith(("settings", "theme-")) and (
                        page.locator('button.swatch').count() != 5
                        or page.locator('button.swatch[aria-pressed="true"]').count() != 1
                        or page.locator('form.configure input[type="checkbox"]').count() != 20
                        or page.locator('input[name="webhook"]').input_value()
                        or page.locator('#agents form[action="/auth/create"]').count() != 1
                        or page.locator('#agents form[action="/auth/invite"]:visible').count() != 1
                        or page.locator('#agents a[href="/agent"]').count() != 1
                        or page.locator('#agent-invite').count()
                        or page.locator('#agents form[action="/auth/logout"]').count() != 1
                        or page.locator('#agents form[action="/auth/revoke"]').count() != (0 if name == "settings" else 3)
                        or page.locator('#agent-key').count()
                    ):
                        issues.append("incomplete settings, webhook reflected or key visible")
                    if name.startswith("sign-in") and (
                        page.locator('form').count() != 1
                        or page.locator('form[action="/login"][method="post"] #login-code').count() != 1
                        or page.locator('#login-code').input_value()
                        or page.locator('[role="alert"]').count() != int(name == "sign-in-retry")
                    ):
                        issues.append("incorrect sign-in form")
                    if name == "invite-created" and (
                        page.locator('textarea[readonly]').count() != 1
                        or page.locator('#agent-invite').input_value() != "http://127.0.0.1:5580/agent#mgwi_" + "d" * 64
                        or page.locator('a[href*="mgwi_"]').count()
                        or page.locator('a[href="/settings#agents"]').count() != 1
                    ):
                        issues.append("missing one-time link, link in navigation or missing return link")
                    if name == "agent-created" and (
                        page.locator('textarea[readonly]').count() != 2
                        or page.locator('#agent-url').input_value() != "http://127.0.0.1:5580/mcp"
                        or page.locator('#agent-key').input_value() != "mgw_" + "f" * 64
                        or page.locator('a[href="/settings#agents"]').count() != 1
                    ):
                        issues.append("missing server URL, example key or return link")
                    if name in {"rules", "paused", "many-rules", "notification-rules", "closet-rules", "demo-rules"}:
                        total = 5 if name == "closet-rules" else 3
                        if (page.locator(".rule.saved .rule-code > summary:visible").count() != total
                                or page.locator("textarea:visible").count() != 0
                                or page.locator(".rule.saved .rule-toggle button:visible").count() != total):
                            issues.append("expected folded rule editors with visible toggles")
                        if args.screenshots:
                            page.screenshot(path=args.screenshots / f"{name}-folded-{width}-{theme}.png", full_page=True)
                        if name == "rules":
                            issues.extend(check_rule_editor(page))
                        page.evaluate("""() => {
                            for (const editor of document.querySelectorAll('.rule-code')) editor.open = true;
                        }""")
                        issues.extend(page.evaluate(MEASURE))
                        if (page.locator(".rule.saved textarea:visible").count() != total
                                or page.locator(".rule.saved .remove > summary:visible").count() != total
                                or page.locator(".rule.saved .remove button:visible").count()):
                            issues.append("saved JSON and removal must be directly accessible")
                        page.evaluate("""() => {
                            for (const el of document.querySelectorAll(
                              '.remove,.new-rule,.advanced-rule,.rule-reference,.rule-samples,.rule-devices details:first-child')) {
                                el.open = true;
                            }
                        }""")
                        issues.extend(page.evaluate(MEASURE))
                        if (page.locator(".rule.saved .remove button:visible").count() != total
                                or page.locator(".rule.saved .json-form input[name=catalog]").count() != total
                                or page.locator(".new-rule .rule-choice select[name=event]:visible").count() != 1
                                or page.get_by_role("button", name="Check syntax", exact=True).count() != total + 1):
                            issues.append("missing JSON editor, catalog version or syntax check")
                        if name == "closet-rules":
                            body = page.locator(".rule.saved textarea").evaluate_all(
                                "els => els.map(el => JSON.parse(el.value))")
                            if ([e["when"]["event"] for e in body] !=
                                    ["single_press", "single_press", "motion_detected", "opened", "closed"]
                                    or body[0]["when"]["button"] != "ON" or body[1]["when"]["button"] != "OFF"
                                    or body[2]["then"]["off_after_clear_seconds"] != 90):
                                issues.append("incorrect closet JSON")
                    elif name not in {"pair", "install-choose"} and "<details" in html:
                        page.evaluate("() => { for (const panel of document.querySelectorAll('details')) panel.open = true }")
                        issues.extend(page.evaluate(MEASURE))
                    if issues:
                        print(theme, width, name, issues[:5], flush=True)
                        failures += 1
                    if args.screenshots:
                        path = args.screenshots / f"{name}-{width}-{theme}.png"
                        page.screenshot(path=path, full_page=True)
            page.close()
        browser.close()
    print(f"Checked {2 * len(samples) * len(args.widths)} layouts, {failures} failed")
    return int(failures > 0)


if __name__ == "__main__":
    raise SystemExit(main())
