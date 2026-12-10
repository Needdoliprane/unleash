// SPDX-License-Identifier: Apache-2.0

import { expect, test as base, type Page } from "@playwright/test";
import { redactSecrets } from "./auth";

export type ExpectedFailureRule = {
  readonly status?: number;
  readonly urlPattern: RegExp;
};

export type StrictGuard = {
  /** Registers a deliberate negative test expectation (e.g. viewer 403 or invalid-form 4xx). */
  allowHttpError(rule: ExpectedFailureRule): void;
  /** Registers a deliberate expected console error pattern (e.g. simulated network abort). */
  allowConsoleError(pattern: RegExp): void;
  /** Runs all strict UI hygiene checks on the currently visible primary surface. */
  assertSurfaceClean(options?: {
    readonly forbiddenSub?: string;
    readonly checkJargon?: boolean;
    readonly checkOverflow?: boolean;
    readonly checkUuids?: boolean;
  }): Promise<void>;
  /** Verifies zero secrets/JWTs/passwords exist in storage, cookies, or rendered DOM. */
  assertZeroSecretsInBrowser(extraSecrets?: readonly string[]): Promise<void>;
  /** Explicitly flushes & validates zero unexpected console/page/HTTP/CSP errors so far. */
  assertZeroRuntimeErrors(): Promise<void>;
};

type StrictFixtures = {
  readonly strictGuard: StrictGuard;
};

const UUID_V4_PATTERN =
  /\b[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\b/gi;

const BANNED_PRIMARY_JARGON: readonly RegExp[] = [
  /\bINV-\d{3}\b/,
  /\bADR-\d{2}\b/,
  /\bF019\b/,
  /\bActionBroker\b/,
  /\bWireDialect\b/,
  /\bSecretRef\b/,
  /\bJournalLock\b/,
  /\bmax_inflight\b/,
  /\bNDJSON\b/,
  /\bmodel_policy=forbidden\b/,
  /\bunleashd\b/i,
  /\bapproval_v1\b/,
];

/**
 * Extracts primary visible text while excluding collapsed `<details>` technical drawers
 * and screen-reader-only live announcements.
 */
async function extractPrimaryVisibleText(page: Page): Promise<string> {
  return page.evaluate(() => {
    const root = document.body;
    const parts: string[] = [];
    const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
    let node: Node | null = walker.nextNode();
    while (node !== null) {
      const parent = node.parentElement;
      if (parent) {
        const closedDetails = parent.closest("details:not([open])");
        const technicalDrawer = parent.closest(
          '[data-testid="technical-details"], [data-testid="structured-detail-raw"], .technical-details-body',
        );
        const isSrOnly = parent.closest(".sr-only");
        const style = window.getComputedStyle(parent);
        const hidden =
          style.display === "none" ||
          style.visibility === "hidden" ||
          parent.hasAttribute("hidden");
        if (!closedDetails && !technicalDrawer && !isSrOnly && !hidden) {
          const text = node.textContent?.trim() ?? "";
          if (text.length > 0) {
            parts.push(text);
          }
        }
      }
      node = walker.nextNode();
    }
    return parts.join(" ");
  });
}

export async function assertZeroHorizontalOverflow(page: Page): Promise<void> {
  const metrics = await page.evaluate(() => ({
    scrollWidth: document.documentElement.scrollWidth,
    clientWidth: document.documentElement.clientWidth,
  }));
  expect(
    metrics.scrollWidth,
    `Débordement horizontal détecté : scrollWidth=${String(metrics.scrollWidth)}px > clientWidth=${String(metrics.clientWidth)}px`,
  ).toBeLessThanOrEqual(metrics.clientWidth);
}

export const test = base.extend<StrictFixtures>({
  strictGuard: async ({ page }, use) => {
    const consoleErrors: string[] = [];
    const pageErrors: string[] = [];
    const httpErrors: string[] = [];
    const allowedHttp: ExpectedFailureRule[] = [];
    const allowedConsole: RegExp[] = [];

    await page.addInitScript(() => {
      const bucket: Array<{
        readonly blockedURI: string;
        readonly violatedDirective: string;
      }> = [];
      (
        window as unknown as {
          __unleashE2eCspViolations?: Array<{
            readonly blockedURI: string;
            readonly violatedDirective: string;
          }>;
        }
      ).__unleashE2eCspViolations = bucket;
      window.addEventListener("securitypolicyviolation", (event) => {
        bucket.push({
          blockedURI: event.blockedURI,
          violatedDirective: event.violatedDirective,
        });
      });
    });

    const onConsole = (msg: { type(): string; text(): string }): void => {
      if (msg.type() !== "error") {
        return;
      }
      const text = redactSecrets(msg.text());
      if (allowedConsole.some((rule) => rule.test(text))) {
        return;
      }
      consoleErrors.push(text);
    };

    const onPageError = (error: Error): void => {
      pageErrors.push(redactSecrets(error.message));
    };

    const onResponse = (response: {
      url(): string;
      status(): number;
      request(): { method(): string };
    }): void => {
      const status = response.status();
      if (status < 400) {
        return;
      }
      const url = response.url();
      const matched = allowedHttp.some(
        (rule) =>
          (rule.status === undefined || rule.status === status) && rule.urlPattern.test(url),
      );
      if (matched) {
        return;
      }
      httpErrors.push(
        `${response.request().method()} ${redactSecrets(url)} -> HTTP ${String(status)}`,
      );
    };

    page.on("console", onConsole);
    page.on("pageerror", onPageError);
    page.on("response", onResponse);

    const readCspViolations = async (): Promise<
      readonly { readonly blockedURI: string; readonly violatedDirective: string }[]
    > => {
      try {
        return await page.evaluate(() => {
          const w = window as unknown as {
            __unleashE2eCspViolations?: Array<{
              readonly blockedURI: string;
              readonly violatedDirective: string;
            }>;
          };
          return w.__unleashE2eCspViolations ?? [];
        });
      } catch {
        return [];
      }
    };

    const assertZeroRuntimeErrors = async (): Promise<void> => {
      const cspViolations = await readCspViolations();
      expect(
        consoleErrors,
        `Erreurs console JS inattendues : ${consoleErrors.join(" | ")}`,
      ).toEqual([]);
      expect(pageErrors, `Exceptions pageerror non capturées : ${pageErrors.join(" | ")}`).toEqual(
        [],
      );
      expect(httpErrors, `Réponses HTTP 4xx/5xx involontaires : ${httpErrors.join(" | ")}`).toEqual(
        [],
      );
      expect(cspViolations, `Violations CSP détectées : ${JSON.stringify(cspViolations)}`).toEqual(
        [],
      );
    };

    const guard: StrictGuard = {
      allowHttpError(rule) {
        allowedHttp.push(rule);
      },
      allowConsoleError(pattern) {
        allowedConsole.push(pattern);
      },
      async assertSurfaceClean(options = {}) {
        const {
          forbiddenSub,
          checkJargon = true,
          checkOverflow = true,
          checkUuids = true,
        } = options;

        if (checkOverflow) {
          await assertZeroHorizontalOverflow(page);
        }

        const primaryText = await extractPrimaryVisibleText(page);

        if (forbiddenSub && forbiddenSub.length > 0) {
          expect(
            primaryText.includes(forbiddenSub),
            "Identifiant OIDC sub brut exposé sur la surface principale",
          ).toBe(false);
        }

        if (checkUuids) {
          const uuids = primaryText.match(UUID_V4_PATTERN) ?? [];
          expect(uuids, `UUID brut exposé sur la surface principale : ${uuids.join(", ")}`).toEqual(
            [],
          );
        }

        if (checkJargon) {
          const matchedJargon = BANNED_PRIMARY_JARGON.filter((pattern) =>
            pattern.test(primaryText),
          ).map((pattern) => pattern.source);
          expect(
            matchedJargon,
            `Jargon technique interne visible sur la surface principale : ${matchedJargon.join(", ")}`,
          ).toEqual([]);
        }
      },
      async assertZeroSecretsInBrowser(extraSecrets = []) {
        const snapshot = await page.evaluate(() => {
          const localEntries: string[] = [];
          for (let i = 0; i < window.localStorage.length; i += 1) {
            const k = window.localStorage.key(i);
            if (k !== null) {
              localEntries.push(`${k}=${window.localStorage.getItem(k) ?? ""}`);
            }
          }
          const sessionEntries: string[] = [];
          for (let i = 0; i < window.sessionStorage.length; i += 1) {
            const k = window.sessionStorage.key(i);
            if (k !== null) {
              sessionEntries.push(`${k}=${window.sessionStorage.getItem(k) ?? ""}`);
            }
          }
          return {
            local: localEntries.join("\n"),
            session: sessionEntries.join("\n"),
            cookies: document.cookie,
            domText: document.body.innerText,
          };
        });

        const jwtRegex = /\beyJ[0-9A-Za-z_-]{10,}\.[0-9A-Za-z_-]{10,}\.[0-9A-Za-z_-]{10,}\b/;
        const apiKeyRegex =
          /\b(?:AIza[0-9A-Za-z_-]{20,}|sk-[0-9A-Za-z_-]{16,}|ghp_[0-9A-Za-z]{20,})\b/;

        for (const [surface, content] of Object.entries(snapshot)) {
          expect(jwtRegex.test(content), `Jeton JWT détecté dans ${surface}`).toBe(false);
          expect(apiKeyRegex.test(content), `Clé API détectée dans ${surface}`).toBe(false);
          for (const secret of extraSecrets) {
            if (secret.length >= 6) {
              expect(content.includes(secret), `Secret sensible exposé dans ${surface}`).toBe(
                false,
              );
            }
          }
        }
        // Session cookie MUST be HttpOnly (never readable via document.cookie).
        expect(
          snapshot.cookies.includes("__Host-unleash_session"),
          "Cookie de session exposé à document.cookie (HttpOnly manquant)",
        ).toBe(false);
      },
      assertZeroRuntimeErrors,
    };

    // eslint-disable-next-line react-hooks/rules-of-hooks
    await use(guard);

    page.off("console", onConsole);
    page.off("pageerror", onPageError);
    page.off("response", onResponse);

    await assertZeroRuntimeErrors();
  },
});

export { expect };
