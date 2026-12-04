#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Check that the demo notice fits its content in Chromium at the supplied local preview."""

import argparse
from urllib.parse import urlparse

from playwright.sync_api import sync_playwright


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("url", help="Base URL of the renderer preview on loopback")
    parser.add_argument("--channel", default="chrome")
    args = parser.parse_args()
    base = args.url.rstrip("/") + "/"
    url = urlparse(base)
    if url.scheme != "http" or url.hostname != "127.0.0.1" or url.username or url.path != "/":
        parser.error("expected a local renderer preview at http://127.0.0.1:PORT/")
    failures = []
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel=args.channel)
        for width in (320, 390, 768, 1440):
            for theme in ("light", "dark"):
                page = browser.new_page(viewport={"width": width, "height": 920}, color_scheme=theme)
                try:
                    page.route("**/*", lambda route: route.continue_()
                               if route.request.url.startswith(base) else route.abort())
                    page.goto(base + "?demo=1")
                    app = page.locator(".app-shell")
                    if app.get_attribute("data-theme") != theme:
                        page.get_by_test_id("theme-toggle").click()
                    page.locator("#space-tab-settings").click()
                    notice = page.get_by_test_id("demo-mode-banner")
                    metrics = notice.evaluate("""notice => {
                        const banner = notice.getBoundingClientRect();
                        const children = [...notice.children].map(node => node.getBoundingClientRect());
                        const content = Math.max(...children.map(box => box.bottom))
                            - Math.min(...children.map(box => box.top));
                        const style = getComputedStyle(notice);
                        const padding = parseFloat(style.paddingTop) + parseFloat(style.paddingBottom)
                            + parseFloat(style.borderTopWidth) + parseFloat(style.borderBottomWidth);
                        return {bannerHeight: banner.height, contentHeight: content, padding};
                    }""")
                    excess = metrics["bannerHeight"] - metrics["contentHeight"] - metrics["padding"]
                    print(f"{width:4}px {theme:5} notice={metrics['bannerHeight']:.1f}px "
                          f"content={metrics['contentHeight']:.1f}px excess={excess:.1f}px")
                    if excess > 2:
                        failures.append((width, theme, excess))
                finally:
                    page.close()
        browser.close()
    if failures:
        raise SystemExit(f"Demo notice reserves unused vertical space: {failures}")


if __name__ == "__main__":
    main()
