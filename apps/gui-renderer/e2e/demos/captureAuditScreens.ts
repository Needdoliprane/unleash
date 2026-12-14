// SPDX-License-Identifier: Apache-2.0
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { chromium, type Page } from "@playwright/test";

type AuditManifest = {
  readonly baseUrl: string;
  readonly guardControlUrl?: string;
  readonly mainStorageState?: string;
  readonly projectName: string;
  readonly thirdProjectName?: string;
  readonly complexDraftId?: string;
  readonly hell26DraftId?: string;
};

type AuditMetric = {
  readonly label: string;
  readonly viewport: { readonly width: number; readonly height: number };
  readonly overflowPx: number;
  readonly mainHeight: number;
  readonly frontUuids: readonly string[];
  readonly frontRawTokens: readonly string[];
  readonly largeSparseBlocks: readonly {
    readonly className: string;
    readonly width: number;
    readonly height: number;
    readonly textLen: number;
  }[];
};

function resolveChromiumExecutable(): string | undefined {
  const explicit = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH?.trim();
  if (explicit && existsSync(explicit)) return explicit;
  const cacheDirs = [
    process.env.PLAYWRIGHT_BROWSERS_PATH?.trim(),
    join(homedir(), "Library", "Caches", "ms-playwright"),
    join(homedir(), ".cache", "ms-playwright"),
  ].filter((d): d is string => Boolean(d));
  for (const dir of cacheDirs) {
    if (!existsSync(dir)) continue;
    const versions = readdirSync(dir)
      .filter((e) => /^chromium-\d+$/.test(e))
      .sort()
      .reverse();
    for (const v of versions) {
      for (const rel of [
        [
          "chrome-mac-arm64",
          "Google Chrome for Testing.app",
          "Contents",
          "MacOS",
          "Google Chrome for Testing",
        ],
        [
          "chrome-mac",
          "Google Chrome for Testing.app",
          "Contents",
          "MacOS",
          "Google Chrome for Testing",
        ],
        ["chrome-linux", "chrome"],
      ]) {
        const cand = join(dir, v, ...rel);
        if (existsSync(cand)) return cand;
      }
    }
  }
  return undefined;
}

const UUID_RE = /\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/gi;
const RAW_TOKEN_RE =
  /\b(state:[a-z_]+|not dispatched|approval_required|outcome_unknown|awaiting_human)\b/gi;

async function collectDomAudit(page: Page, label: string): Promise<AuditMetric> {
  return page.evaluate(
    ({ screenLabel, uuidPattern, rawPattern }) => {
      const root = document.documentElement;
      const doc = document as unknown as {
        body: HTMLElement | null;
        querySelector: (sel: string) => Element | null;
        querySelectorAll: (sel: string) => NodeListOf<Element>;
      };
      const bodyText = doc.body?.innerText ?? "";
      const clone = doc.body?.cloneNode(true);
      if (clone instanceof HTMLElement) {
        for (const det of clone.querySelectorAll("details:not([open])")) {
          det.remove();
        }
      }
      const visibleFrontText = clone instanceof HTMLElement ? clone.innerText : bodyText;
      const uuidMatches = visibleFrontText.match(new RegExp(uuidPattern, "gi")) ?? [];
      const rawMatches = visibleFrontText.match(new RegExp(rawPattern, "gi")) ?? [];

      const overflowPx = Math.max(0, root.scrollWidth - root.clientWidth);
      const mainEl = doc.querySelector("main") ?? doc.body;
      const mainRect = mainEl ? mainEl.getBoundingClientRect() : { height: 0 };
      const emptyBlocks: {
        readonly className: string;
        readonly width: number;
        readonly height: number;
        readonly textLen: number;
      }[] = [];
      for (const el of doc.querySelectorAll(
        ".space-split-detail, .space-empty-state, .workflow-graph-surface, .space-panel",
      )) {
        const r = el.getBoundingClientRect();
        if (r.width >= 300 && r.height >= 260) {
          const txtLen = (el as HTMLElement).innerText.trim().length;
          if (txtLen < 80) {
            emptyBlocks.push({
              className: typeof el.className === "string" ? el.className : "",
              width: Math.round(r.width),
              height: Math.round(r.height),
              textLen: txtLen,
            });
          }
        }
      }
      return {
        label: screenLabel,
        viewport: { width: window.innerWidth, height: window.innerHeight },
        overflowPx,
        mainHeight: Math.round(mainRect.height),
        frontUuids: [...new Set(uuidMatches)].slice(0, 8),
        frontRawTokens: [...new Set(rawMatches)].slice(0, 10),
        largeSparseBlocks: emptyBlocks.slice(0, 6),
      };
    },
    { screenLabel: label, uuidPattern: UUID_RE.source, rawPattern: RAW_TOKEN_RE.source },
  );
}

async function selectProject(page: Page, name: string): Promise<void> {
  const combo = page.getByRole("combobox", { name: "Projet actif" });
  await combo.waitFor({ state: "visible", timeout: 15_000 });
  const cur = (await combo.inputValue()).trim();
  if (cur === name) return;
  await combo.click();
  await combo.fill(name);
  const opt = page.getByRole("option", { name }).first();
  if (await opt.isVisible({ timeout: 3000 }).catch(() => false)) {
    await opt.click();
  } else {
    await page.keyboard.press("Enter");
  }
  await page.waitForTimeout(600);
}

async function goToSpace(page: Page, spaceId: string): Promise<void> {
  const panel = page.locator(`#space-panel-${spaceId}`);
  if (await panel.isVisible().catch(() => false)) return;
  const tab = page.locator(`#space-tab-${spaceId}`);
  if (!(await tab.isVisible().catch(() => false))) {
    const menuBtn = page.getByRole("button", { name: "Menu de navigation" });
    await menuBtn.waitFor({ state: "visible", timeout: 10_000 });
    await menuBtn.click();
  }
  await tab.waitFor({ state: "visible", timeout: 10_000 });
  await tab.click();
  await panel.waitFor({ state: "visible", timeout: 15_000 });
  await page.waitForTimeout(550);
}

async function main(): Promise<void> {
  const manifestPath = process.env.UNLEASH_DEMO_MANIFEST?.trim();
  if (!manifestPath || !existsSync(manifestPath)) {
    throw new Error(`UNLEASH_DEMO_MANIFEST missing: ${String(manifestPath)}`);
  }
  const manifest = JSON.parse(readFileSync(manifestPath, "utf8")) as AuditManifest;
  const outRoot = process.env.UNLEASH_AUDIT_OUT_DIR?.trim() || "/tmp/g0033-ux-audit/after";
  mkdirSync(join(outRoot, "desktop"), { recursive: true });
  mkdirSync(join(outRoot, "mobile"), { recursive: true });

  const executablePath = resolveChromiumExecutable();
  const browser = await chromium.launch({
    headless: true,
    ...(executablePath ? { executablePath } : {}),
    args: ["--disable-background-networking", "--no-first-run"],
  });

  const findings: AuditMetric[] = [];
  const capture = async (
    page: Page,
    folder: string,
    filename: string,
    label: string,
  ): Promise<void> => {
    await page.waitForTimeout(450);
    const fullPath = join(outRoot, folder, `${filename}.png`);
    await page.screenshot({ path: fullPath, fullPage: false });
    const metrics = await collectDomAudit(page, `${folder}/${filename} (${label})`);
    findings.push(metrics);
  };

  try {
    if (manifest.guardControlUrl) {
      const modeResp = await fetch(`${manifest.guardControlUrl}/guard/mode`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ mode: "require_approval" }),
      });
      if (!modeResp.ok) {
        throw new Error(`Guard mode require_approval failed: HTTP ${String(modeResp.status)}`);
      }
    }

    const ctxD = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      locale: "fr-FR",
      timezoneId: "Europe/Paris",
      ignoreHTTPSErrors: true,
      ...(manifest.mainStorageState ? { storageState: manifest.mainStorageState } : {}),
    });
    const pageD = await ctxD.newPage();
    await pageD.goto(manifest.baseUrl, { waitUntil: "domcontentloaded" });
    await pageD.locator("#space-tab-chat").waitFor({ state: "visible", timeout: 25_000 });
    await selectProject(pageD, manifest.projectName);
    await pageD.waitForTimeout(700);

    await goToSpace(pageD, "chat");
    await capture(pageD, "desktop", "01-chat-populated", "ChatSpace peuplé");

    await goToSpace(pageD, "overview");
    await capture(pageD, "desktop", "02-overview", "OverviewSpace");

    await goToSpace(pageD, "workflows");
    await capture(pageD, "desktop", "03a-workflows-runs", "Workflows Exécutions");

    await pageD
      .getByRole("button", { name: /Brouillons/i })
      .first()
      .click();
    await pageD.waitForTimeout(600);
    await capture(pageD, "desktop", "03b-workflows-drafts", "Workflows Brouillons");

    const loadTier4Btn = pageD.getByTestId("tier-preset-load-tier-4-enfer-26").first();
    if (await loadTier4Btn.isVisible({ timeout: 4000 }).catch(() => false)) {
      await loadTier4Btn.click();
      await pageD
        .getByTestId("workflow-scale-summary")
        .first()
        .waitFor({ state: "visible", timeout: 15_000 })
        .catch(() => {});
      await pageD.waitForTimeout(600);
      const fitBtn = pageD.getByRole("button", { name: "Ajuster à la vue" }).first();
      if (await fitBtn.isVisible({ timeout: 2000 }).catch(() => false)) {
        await fitBtn.click();
        await pageD.waitForTimeout(500);
      }
      await pageD
        .locator(".workflow-graph")
        .first()
        .scrollIntoViewIfNeeded()
        .catch(() => {});
    }
    await capture(
      pageD,
      "desktop",
      "03c-workflows-26steps",
      "Workflows Config de l'Enfer 26 étapes",
    );

    const scaleSummaryD = pageD.getByTestId("workflow-scale-summary").first();
    if (await scaleSummaryD.isVisible({ timeout: 4000 }).catch(() => false)) {
      await pageD.getByTestId("workflow-collapse-all").first().click();
      await pageD.waitForTimeout(300);
      await scaleSummaryD.scrollIntoViewIfNeeded().catch(() => {});
      await capture(
        pageD,
        "desktop",
        "03c2-workflows-scale-workbench",
        "Workflows Workbench grande échelle replié",
      );
    }

    await pageD
      .getByRole("button", { name: /Automatisations/i })
      .first()
      .click();
    await pageD.waitForTimeout(600);
    await capture(pageD, "desktop", "03d-workflows-automations", "AutomationsSpace");

    if (manifest.thirdProjectName) {
      await selectProject(pageD, manifest.thirdProjectName);
      await pageD
        .getByRole("button", { name: /Exécutions/i })
        .first()
        .click();
      await pageD.waitForTimeout(600);
      await capture(pageD, "desktop", "03e-workflows-empty", "Workflows état vide");
      await selectProject(pageD, manifest.projectName);
    }

    await goToSpace(pageD, "conversations");
    await capture(pageD, "desktop", "04-missions", "Missions & Échanges");

    await goToSpace(pageD, "agents");
    await capture(pageD, "desktop", "05-agents", "AgentsSpace N+2/N+1/N");

    await goToSpace(pageD, "knowledge");
    await capture(pageD, "desktop", "06-knowledge", "KnowledgeSpace");

    await goToSpace(pageD, "activity");
    await capture(pageD, "desktop", "07-terminals", "Activité et terminaux");

    await goToSpace(pageD, "reports");
    await capture(pageD, "desktop", "08-reports", "ReportsSpace");

    await goToSpace(pageD, "skills");
    await capture(pageD, "desktop", "09-studio", "Atelier Compétences");

    await goToSpace(pageD, "connectors");
    await capture(pageD, "desktop", "10-connectors", "Connecteurs");

    await goToSpace(pageD, "workspaces");
    await capture(pageD, "desktop", "11-workspaces", "Espaces de travail");

    await goToSpace(pageD, "settings");
    await capture(pageD, "desktop", "12a-settings-models", "Paramètres Modèles IA");

    await pageD.getByRole("tab", { name: "Système & Sauvegardes" }).click();
    await pageD.waitForTimeout(500);
    const backupRegion = pageD.getByRole("region", { name: "Sauvegardes et restauration" });
    const backupBtn = backupRegion.getByRole("button", { name: "Créer une sauvegarde" }).first();
    if (await backupBtn.isVisible({ timeout: 3000 }).catch(() => false)) {
      await backupBtn.click();
      await backupRegion
        .getByTestId("selected-backup-summary")
        .getByText(/Approbation requise/i)
        .waitFor({ state: "visible", timeout: 15_000 })
        .catch(() => {});
      await pageD.waitForTimeout(600);
    }
    await capture(pageD, "desktop", "12d-settings-maintenance", "Paramètres Système & Sauvegardes");

    await pageD.getByRole("tab", { name: "Sécurité & Garde" }).click();
    await pageD.waitForTimeout(500);
    const refreshGuardBtn = pageD
      .getByRole("button", { name: /Actualiser les protections/i })
      .first();
    if (await refreshGuardBtn.isVisible({ timeout: 3000 }).catch(() => false)) {
      await refreshGuardBtn.click();
      await pageD.waitForTimeout(700);
    }
    const examineBtn = pageD.getByRole("button", { name: /Examiner/i }).first();
    if (await examineBtn.isVisible({ timeout: 6000 }).catch(() => false)) {
      await examineBtn.click();
      await pageD.waitForTimeout(500);
    }
    await capture(
      pageD,
      "desktop",
      "12b-settings-guard-approval",
      "Paramètres Sécurité & Garde + Approbation",
    );

    await pageD.getByRole("tab", { name: "Budgets & Capacité" }).click();
    await pageD.waitForTimeout(500);
    await capture(pageD, "desktop", "12c-settings-capacity", "Paramètres Budgets & Capacité");

    await pageD.getByRole("tab", { name: "Modèles IA" }).click();
    await pageD.waitForTimeout(450);
    const addProvBtn = pageD.getByTestId("provider-wizard-open").first();
    if (await addProvBtn.isVisible({ timeout: 3000 }).catch(() => false)) {
      await addProvBtn.click();
      await pageD.waitForTimeout(450);
      await capture(pageD, "desktop", "13c-modal-provider-wizard", "Modale ProviderSetupWizard");
      await pageD.keyboard.press("Escape");
      await pageD.waitForTimeout(300);
    }

    await goToSpace(pageD, "workflows");
    const openWizBtn = pageD.locator('[data-testid="workflow-wizard-open"]').first();
    if (await openWizBtn.isVisible({ timeout: 3000 }).catch(() => false)) {
      await openWizBtn.click();
      await pageD.waitForTimeout(450);
      await capture(pageD, "desktop", "13a-modal-workflow-wizard", "Modale WorkflowCreationWizard");
      await pageD.keyboard.press("Escape");
      await pageD.waitForTimeout(300);
    }

    await pageD
      .getByRole("button", { name: /Brouillons/i })
      .first()
      .click();
    await pageD.waitForTimeout(500);
    const aiAssistBtn = pageD.getByTestId("ai-logic-assist-trigger").first();
    if (!(await aiAssistBtn.isVisible({ timeout: 2500 }).catch(() => false))) {
      const tier4Btn2 = pageD.getByTestId("tier-preset-load-tier-4-enfer-26").first();
      if (await tier4Btn2.isVisible({ timeout: 3000 }).catch(() => false)) {
        await tier4Btn2.click();
        await pageD.waitForTimeout(600);
      }
    }
    if (await aiAssistBtn.isVisible({ timeout: 4000 }).catch(() => false)) {
      await aiAssistBtn.click();
      await pageD.waitForTimeout(450);
      await capture(pageD, "desktop", "13b-modal-ai-assist", "Modale AiLogicAssistModal");
      await pageD.keyboard.press("Escape");
      await pageD.waitForTimeout(300);
    }

    await pageD.keyboard.press("Meta+k");
    await pageD.waitForTimeout(450);
    await capture(pageD, "desktop", "13d-modal-command-palette", "Palette de commandes Cmd+K");
    await pageD.keyboard.press("Escape");

    await ctxD.close();

    const ctxM = await browser.newContext({
      viewport: { width: 390, height: 844 },
      locale: "fr-FR",
      timezoneId: "Europe/Paris",
      ignoreHTTPSErrors: true,
      ...(manifest.mainStorageState ? { storageState: manifest.mainStorageState } : {}),
    });
    const pageM = await ctxM.newPage();
    await pageM.goto(manifest.baseUrl, { waitUntil: "domcontentloaded" });
    await pageM
      .locator("#space-tab-chat")
      .or(pageM.getByRole("button", { name: "Menu de navigation" }))
      .first()
      .waitFor({ state: "visible", timeout: 25_000 });
    await selectProject(pageM, manifest.projectName);

    const mobileSpaces: readonly (readonly [string, string])[] = [
      ["chat", "01-chat"],
      ["overview", "02-overview"],
      ["workflows", "03a-workflows-runs"],
      ["conversations", "04-missions"],
      ["agents", "05-agents"],
      ["knowledge", "06-knowledge"],
      ["activity", "07-terminals"],
      ["reports", "08-reports"],
      ["skills", "09-studio"],
      ["connectors", "10-connectors"],
      ["workspaces", "11-workspaces"],
      ["settings", "12a-settings-models"],
    ];
    for (const [id, fname] of mobileSpaces) {
      await goToSpace(pageM, id);
      await capture(pageM, "mobile", fname, `Mobile ${id}`);
      if (id === "workflows") {
        await pageM
          .getByRole("button", { name: /Brouillons/i })
          .first()
          .click();
        await capture(pageM, "mobile", "03b-workflows-drafts", "Mobile Workflows Brouillons");
        const tier4Mobile = pageM.getByTestId("tier-preset-load-tier-4-enfer-26").first();
        if (await tier4Mobile.isVisible({ timeout: 3000 }).catch(() => false)) {
          await tier4Mobile.click();
          await pageM
            .getByTestId("workflow-collapse-all")
            .first()
            .click()
            .catch(() => {});
          await pageM
            .getByTestId("workflow-scale-summary")
            .first()
            .scrollIntoViewIfNeeded()
            .catch(() => {});
          await capture(
            pageM,
            "mobile",
            "03b2-workflows-scale-workbench",
            "Mobile Workbench 26 étapes",
          );
        }
        await pageM
          .getByRole("button", { name: /Automatisations/i })
          .first()
          .click();
        await capture(pageM, "mobile", "03c-workflows-automations", "Mobile Automations");
      }
      if (id === "settings") {
        await pageM.getByRole("tab", { name: "Sécurité & Garde" }).click();
        await capture(pageM, "mobile", "12b-settings-guard", "Mobile Sécurité & Garde");
        await pageM.getByRole("tab", { name: "Budgets & Capacité" }).click();
        await capture(pageM, "mobile", "12c-settings-capacity", "Mobile Budgets & Capacité");
        await pageM.getByRole("tab", { name: "Système & Sauvegardes" }).click();
        await capture(pageM, "mobile", "12d-settings-maintenance", "Mobile Système & Sauvegardes");
      }
    }
    await ctxM.close();

    if (manifest.guardControlUrl) {
      await fetch(`${manifest.guardControlUrl}/guard/mode`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ mode: "allow" }),
      });
    }

    writeFileSync(join(outRoot, "audit-metrics.json"), JSON.stringify(findings, null, 2), "utf8");
    console.log(
      `[AUDIT CAPTURE OK] ${String(findings.length)} captures sauvegardées sous ${outRoot}`,
    );
  } finally {
    await browser.close();
  }
}

main().catch((err: unknown) => {
  console.error(err);
  process.exit(1);
});
