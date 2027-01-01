"""Drive the in-memory demo through the browser with page scripts disabled."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile

from playwright.sync_api import expect, sync_playwright


def exercise(page):
    def navigate(path):
        page.locator(f'nav a[href="{path}"]').click()

    def press_and_check(button, state):
        switch = page.get_by_role("form", name="Simulate BILRESA dual button")
        switch.get_by_role("button", name=f"Press {button}").click()
        expect(page.locator('button[name="state"][aria-pressed="true"]')).to_have_attribute("value", state)

    def rule(name):
        return page.get_by_role("article", name=name, exact=True)

    page.goto("http://127.0.0.1:5580/")
    page.get_by_role("link", name="Try sample devices").click()
    if page.viewport_size["width"] < 500:
        navigate("/settings")
        page.locator('button[name="theme"][value="solarized"]').click()
        expect(page.locator("html")).to_have_attribute("data-theme", "solarized")
    navigate("/rules")
    cards = page.locator(".rule.saved")
    expect(cards).to_have_count(3)
    page.locator(".new-rule > summary").click()
    page.locator('select[name="event"]').select_option(label="Press Button 1 once on BILRESA dual button")
    page.get_by_role("button", name="Choose action").click()
    page.locator('select[name="power"]').select_option(label="Turn off Closet light")
    page.get_by_label("Rule name").fill("Evening")
    page.get_by_role("button", name="Preview rule").click()
    expect(page.locator(".rule-preview")).to_contain_text("Turn off Closet light")
    page.get_by_role("button", name="Save rule").click()
    expect(cards).to_have_count(4)
    navigate("/")
    expect(page.locator('button[value="on"][name="state"]')).to_have_attribute("aria-pressed", "true")
    press_and_check(1, "off")

    # Edit a paused rule. Invalid input must survive the round trip, and a
    # successful edit must preserve the paused status and original binding.
    navigate("/rules")
    evening = rule("Evening")
    evening.get_by_role("button", name="Pause Evening").click()
    evening.locator(".rule-code > summary").click()
    editor = evening.get_by_role("textbox", name="Rule JSON")
    expect(editor).to_be_visible()
    saved = json.loads(editor.input_value())
    assert saved["then"] == {"turn_off": "Closet light"}
    editor.fill("{")
    evening.get_by_role("button", name="Check syntax").click()
    expect(page.locator(".check-result.invalid")).to_be_visible()
    retry = page.get_by_role("textbox", name="Rule JSON")
    expect(retry).to_have_value("{")
    saved.update(name="Morning", then={"turn_on": "Closet light"})
    retry.fill(json.dumps(saved))
    page.get_by_role("button", name="Check syntax").click()
    expect(page.locator(".check-result.valid")).to_be_visible()
    page.get_by_role("button", name="Save", exact=True).click()
    expect(cards).to_have_count(4)
    expect(evening).to_have_count(0)
    morning = rule("Morning")
    expect(morning.locator(".rule-state")).to_have_text("Paused")
    navigate("/")
    press_and_check(1, "off")
    navigate("/rules")
    morning.get_by_role("button", name="Resume Morning").click()
    navigate("/")
    press_and_check(1, "on")

    # Reopen the same saved document, then use the alternative form editor.
    navigate("/rules")
    morning.locator(".rule-code > summary").click()
    assert json.loads(morning.get_by_role("textbox", name="Rule JSON").input_value()) == saved
    morning.get_by_role("button", name="Edit with form").click()
    expect(page.get_by_label("Rule name")).to_have_value("Morning")
    page.get_by_text("Change event", exact=True).click()
    page.locator('select[name="event"]').select_option(label="Press Button 2 once on BILRESA dual button")
    page.get_by_role("button", name="Use this event").click()
    page.get_by_role("button", name="Preview rule").click()
    expect(page.locator(".rule-preview")).to_contain_text("Press Button 2 once")
    page.get_by_role("button", name="Save rule").click()
    navigate("/")
    page.get_by_role("button", name="Off", exact=True).click()
    press_and_check(1, "off")
    press_and_check(2, "on")

    # Check the same change in Events before removing the rule.
    navigate("/events")
    page.locator("a.filter-group").click()
    # Stay in the picker longer than the three-second Events refresh.
    page.wait_for_timeout(3500)
    page.locator('.filters a[href="/events/4"]').click()
    expect(page.locator(".changes li").first).to_contain_text("Turned on")
    page.get_by_role("link", name="Pause refresh").click()
    page.locator("a.filter-group").click()
    page.get_by_role("link", name="All devices").click()
    expect(page.get_by_role("link", name="Resume refresh")).to_be_visible()
    navigate("/rules")
    morning.locator(".rule-code > summary").click()
    expect(morning.get_by_role("textbox", name="Rule JSON")).to_be_visible()
    remove = morning.locator(".remove > summary")
    confirm = morning.get_by_role("button", name="Confirm removal")
    remove.click()
    expect(confirm).to_be_visible()
    remove.click()
    expect(confirm).to_be_hidden()
    expect(cards).to_have_count(4)
    remove.click()
    confirm.click()
    expect(cards).to_have_count(3)
    expect(morning).to_have_count(0)
    expect(page.locator(".notice")).to_contain_text("Rule removed.")
    navigate("/")
    page.get_by_role("button", name="Off", exact=True).click()
    press_and_check(2, "off")
    page.get_by_role("button", name="On", exact=True).click()
    navigate("/mesh")
    page.locator('.mesh-plot a[href="/device/4"]').click()
    expect(page.locator(".detail-reports")).to_contain_text("Closet light")
    page.get_by_role("link", name="Exit demo", exact=True).click()
    expect(page.get_by_role("link", name="Try sample devices")).to_be_visible()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--browser", choices=("chromium", "firefox", "webkit"), default="chromium")
    args = parser.parse_args()
    with sync_playwright() as pw, tempfile.TemporaryDirectory() as directory:
        browser = getattr(pw, args.browser).launch()
        # A fresh directory has no gateway state. Wait for our process to
        # bind before connecting so an occupied port never targets a gateway.
        with subprocess.Popen([args.binary.resolve(), "start"], cwd=directory, env={"HOME": directory},
                              stdout=subprocess.PIPE, text=True) as demo:
            try:
                if not demo.stdout.readline().startswith("Open MatterScout at http://127.0.0.1:5580/"):
                    raise RuntimeError("Demo failed to start. Check that port 5580 is free.")
                for width in (390, 1280):
                    page = browser.new_page(java_script_enabled=False, reduced_motion="reduce",
                                            viewport={"width": width, "height": 844})
                    page.set_default_timeout(5000)
                    exercise(page)
                    page.context.close()
                    print(f"Passed the rule workflow at {width}px", flush=True)
            finally:
                demo.terminate()
                demo.wait(timeout=10)
        browser.close()


if __name__ == "__main__":
    main()
