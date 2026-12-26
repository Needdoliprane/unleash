// SPDX-License-Identifier: Apache-2.0
/**
 * Film 14 — Export & Rapports Scellés : Fidélité du Re-Export Markdown/JSON & Comparaison
 * (`qa-cloud` vidéo 1080p FR+EN / `dev-cloud` replay `.probes.json` seul).
 *
 * Promu et consolidé depuis `e2e/pass3/15-reports-create-export-compare.spec.ts`
 * + `e2e/pass5/04-all-12-spaces-100pct-buttons-and-guard-suspend.spec.ts`.
 * Preuves 5 couches :
 * - Création d'un rapport scellé #1 (`CreateReportSnapshot`) avec empreinte SHA-256
 * - Export Markdown (`.md`) + Export JSON (`.json`) via `ReportsSpace` -> vérification CAS `ReadArtifact`
 * - Re-export Markdown du même snapshot -> preuve de fidélité déterministe octet pour octet
 *   (même `sha256` dans `manifest_files` et même `report_content`, `secrets_redacted === true`)
 * - Création d'un second rapport #2 + comparaison structurée `CompareReports` Avant/Après
 * - Persistance F5, sondes IPC `ListReports`, NDJSON pod & VictoriaLogs `0` secret.
 */

import { expect, test, type Page } from "@playwright/test";
import {
  assertNoSecretLeak,
  execUnleashOpQuery,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  probeUnleashPodNdjsonAndEnv,
  queryVictoriaLogsWithRetry,
  selectAndVerifyProjectInTopBar,
  UserJourneyStudio,
  waitUnleashConnected,
} from "./studio";

interface ExportEnvelope {
  readonly schema_version?: number;
  readonly export_id?: string;
  readonly kind?: string;
  readonly report_id?: string;
  readonly format?: string;
  readonly as_of_sequence?: number;
  readonly secrets_redacted?: boolean;
  readonly manifest_files?: ReadonlyArray<{
    readonly path?: string;
    readonly media_type?: string;
    readonly byte_length?: number;
    readonly sha256?: string;
  }>;
  readonly report_content?: string | null;
}

async function readExportArtifact(
  page: Page,
  projectId: string,
  artifactRef: string,
): Promise<ExportEnvelope> {
  const b64 = await page.evaluate(
    async ({ pid, ref }) => {
      const auth = (await (
        await fetch("/api/v1/auth/status", { credentials: "same-origin" })
      ).json()) as { csrf_token: string };
      const res = await fetch("/api/v1/query/ReadArtifact", {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json", "X-Unleash-CSRF": auth.csrf_token },
        body: JSON.stringify({
          project_id: pid,
          payload: { artifact_ref: ref, offset_bytes: 0, limit_bytes: 65_536 },
        }),
      });
      if (res.status !== 200) {
        throw new Error(`ReadArtifact HTTP ${String(res.status)}`);
      }
      const parsed = (await res.json()) as { result?: { data_base64?: string } };
      return parsed.result?.data_base64 ?? "";
    },
    { pid: projectId, ref: artifactRef },
  );
  expect(b64.length).toBeGreaterThan(20);
  const rawUtf8 = Buffer.from(b64, "base64").toString("utf8");
  assertNoSecretLeak(rawUtf8, `ReadArtifact ${artifactRef}`);
  return JSON.parse(rawUtf8) as ExportEnvelope;
}

test.describe("User Journey 14 — Rapports Scellés, Fidélité Re-Export & Comparaison", () => {
  test("Rapport scellé #1, exports MD/JSON, re-export fidèle SHA-256, rapport #2, CompareReports & F5", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const profile = loadActiveProfile();

    const studio = new UserJourneyStudio({
      envDir: profile.campaign,
      filmStem: "14-export-rapports-scelles-fidelite-reexport",
      profile,
      allowExternalNetwork: profile.profile === "cloud",
      story: {
        category: "demo-journey",
        public_demo: true,
        promoted_from_e2e:
          "e2e/pass3/15-reports-create-export-compare.spec.ts + e2e/pass5/04-all-12-spaces-100pct-buttons-and-guard-suspend.spec.ts",
        title_fr: "14 — Export & Rapports Scellés : Fidélité du Re-Export & Comparaison Structurée",
        title_en: "14 — Sealed Reports & Exports: Re-Export Fidelity & Structured Comparison",
        persona_fr: "Claire Moreau — Responsable Audit & Conformité, Astérive Systèmes",
        persona_en: "Claire Moreau — Audit & Compliance Lead, Astérive Systèmes",
        promise_fr:
          "Capturer des rapports scellés par empreinte SHA-256, exporter en Markdown et JSON avec rédaction stricte des secrets, prouver la fidélité octet pour octet du re-export et comparer deux instantanés.",
        promise_en:
          "Capture SHA-256 sealed report snapshots, export Markdown and JSON with strict secret redaction, prove byte-for-byte re-export fidelity, and compare two snapshots cleanly.",
        magic_moments_fr: [
          "Capture d'un instantané scellé SHA-256 directement depuis l'espace Rapports",
          "Export Markdown (.md) puis JSON (.json) avec rédaction automatique des secrets",
          "Re-export Markdown du même rapport produisant une empreinte SHA-256 strictement identique",
          "Comparaison structurée CompareReports Avant/Après sans UUID ni JSON brut exposé",
        ],
        magic_moments_en: [
          "SHA-256 sealed snapshot capture directly inside the Reports space",
          "Markdown (.md) and JSON (.json) exports with automatic secret redaction",
          "Markdown re-export of the same snapshot producing the exact same SHA-256 digest",
          "Structured CompareReports Before/After diff without raw UUIDs or JSON dumps",
        ],
        limits_tested_fr: [
          "Équivalence exacte du contenu et du SHA-256 entre deux exports successifs du même snapshot",
          "Rédaction secrets_redacted=true vérifiée directement dans les artefacts CAS ReadArtifact",
          "Persistance des rapports scellés après F5, IPC ListReports et 0 secret VictoriaLogs",
        ],
        limits_tested_en: [
          "Exact content and SHA-256 equivalence across repeated exports of the same snapshot",
          "secrets_redacted=true verified directly inside CAS ReadArtifact payloads",
          "Sealed report persistence verified across F5, ListReports IPC, and zero log leaks",
        ],
        connected_products: ["unleash", "keycloak-sso"],
      },
    });

    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const uniqueTag = Date.now().toString(36).slice(-4);
    const projectName = `e2e-${studio.runId}-${uniqueTag}-Asterive-Rapports`;

    const { page } = await studio.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    // 1. Créer un projet d'audit dédié via UI + mission active
    await navigateSpace(page, /^Vue d[’']ensemble$/i);
    await page
      .getByRole("button", { name: /^Nouveau projet$/i })
      .first()
      .click();
    const nameInput = page.getByLabel(/Nom du projet/i).first();
    await expect(nameInput).toBeVisible({ timeout: 10_000 });
    await studio.typeHuman(page, nameInput, projectName);

    const [projResp] = await Promise.all([
      page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/CreateProject") && r.request().method() === "POST",
        { timeout: 20_000 },
      ),
      page
        .getByRole("button", { name: /^Créer le projet$/i })
        .first()
        .click(),
    ]);
    expect(projResp.status()).toBe(200);
    const projectId =
      ((await projResp.json().catch(() => ({}))) as { aggregate_id?: string }).aggregate_id ?? "";
    expect(projectId.length).toBeGreaterThan(10);

    await selectAndVerifyProjectInTopBar(page, projectName);
    await studio.narrate(
      page,
      "Projet d'Audit & Rapports Immuables",
      "Audit Project & Immutable Reports",
      "Claire Moreau ouvre l'espace Rapports sur un projet dédié à la preuve d'audit.",
      "Claire Moreau opens the Reports space on a project dedicated to audit evidence.",
      2_400,
    );

    // 2. Espace Rapports : Actualiser + Créer rapport scellé #1
    await navigateSpace(page, /^Rapports$/i);
    const reportsPanel = page.locator("#space-panel-reports");
    await expect(reportsPanel).toBeVisible({ timeout: 15_000 });

    const refreshBtn = reportsPanel.getByRole("button", { name: /^Actualiser$/i }).first();
    await expect(refreshBtn).toBeEnabled({ timeout: 10_000 });
    const [listResp] = await Promise.all([
      page.waitForResponse((r) => r.url().includes("/api/v1/query/ListReports")),
      refreshBtn.click(),
    ]);
    expect(listResp.status()).toBe(200);

    const createBtn = reportsPanel.getByRole("button", { name: /^Créer un rapport$/i }).first();
    await expect(createBtn).toBeEnabled({ timeout: 10_000 });
    const [snap1Resp] = await Promise.all([
      page.waitForResponse(
        (r) =>
          r.url().includes("/api/v1/command/CreateReportSnapshot") &&
          r.request().method() === "POST",
        { timeout: 25_000 },
      ),
      createBtn.click(),
    ]);
    expect(snap1Resp.status()).toBe(200);
    const snap1Receipt = (await snap1Resp.json()) as { aggregate_id?: string };
    const reportId1 = snap1Receipt.aggregate_id ?? "";
    expect(reportId1.length).toBeGreaterThan(10);
    await expect(page.getByTestId("reports-command-feedback")).toBeVisible({ timeout: 15_000 });

    // Ouvrir "Détails techniques" pour montrer l'empreinte SHA-256 scellée
    const techSummary = reportsPanel
      .locator("details > summary", { hasText: /^Détails techniques$/i })
      .first();
    await expect(techSummary).toBeVisible({ timeout: 15_000 });
    await techSummary.click();

    await studio.narrate(
      page,
      "Instantané Scellé #1 & Empreinte SHA-256",
      "Sealed Snapshot #1 & SHA-256 Digest",
      "Le premier rapport scelle son contenu par empreinte SHA-256 et séquence de ledger.",
      "The first report seals its snapshot with a SHA-256 digest and ledger sequence.",
      2_600,
    );

    // 3. Export Markdown (.md) #1 via UI + lecture CAS `ReadArtifact`
    const exportFmt = reportsPanel.getByLabel(/Format d[’']export/i).first();
    await expect(exportFmt).toBeVisible({ timeout: 10_000 });
    const exportBtn = reportsPanel.getByRole("button", { name: /^Exporter$/i }).first();
    await expect(exportBtn).toBeEnabled({ timeout: 10_000 });

    await exportFmt.selectOption("markdown");
    const [md1Resp] = await Promise.all([
      page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/ExportReport") && r.request().method() === "POST",
        { timeout: 25_000 },
      ),
      exportBtn.click(),
    ]);
    expect(md1Resp.status()).toBe(200);
    const md1Receipt = (await md1Resp.json()) as { result_ref?: string };
    const md1Ref = md1Receipt.result_ref ?? "";
    expect(md1Ref.startsWith("export:")).toBe(true);
    const md1Env = await readExportArtifact(page, projectId, md1Ref);
    expect(md1Env.format).toBe("markdown");
    expect(md1Env.secrets_redacted).toBe(true);
    expect(typeof md1Env.report_content).toBe("string");
    expect((md1Env.report_content ?? "").length).toBeGreaterThan(20);
    const md1Sha = md1Env.manifest_files?.[0]?.sha256 ?? "";
    expect(md1Sha.startsWith("sha256:")).toBe(true);

    await studio.narrate(
      page,
      "Export Markdown Scellé & Expurgé",
      "Sealed & Redacted Markdown Export",
      "L'export Markdown génère un artefact CAS vérifié avec rédaction stricte des secrets.",
      "Markdown export writes a verified CAS artifact with strict secret redaction.",
      2_600,
    );

    // 4. Export JSON (.json) via UI + lecture CAS `ReadArtifact`
    await expect(exportBtn).toBeEnabled({ timeout: 15_000 });
    await exportFmt.selectOption("json");
    const [jsonResp] = await Promise.all([
      page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/ExportReport") && r.request().method() === "POST",
        { timeout: 25_000 },
      ),
      exportBtn.click(),
    ]);
    expect(jsonResp.status()).toBe(200);
    const jsonReceipt = (await jsonResp.json()) as { result_ref?: string };
    const jsonRef = jsonReceipt.result_ref ?? "";
    expect(jsonRef.startsWith("export:")).toBe(true);
    const jsonEnv = await readExportArtifact(page, projectId, jsonRef);
    expect(jsonEnv.format).toBe("json");
    expect(jsonEnv.secrets_redacted).toBe(true);
    expect(typeof jsonEnv.report_content).toBe("string");
    const parsedJsonReport = JSON.parse(jsonEnv.report_content ?? "{}") as Record<string, unknown>;
    expect(Object.keys(parsedJsonReport).length).toBeGreaterThan(0);
    const jsonSha = jsonEnv.manifest_files?.[0]?.sha256 ?? "";
    expect(jsonSha.startsWith("sha256:")).toBe(true);

    await studio.narrate(
      page,
      "Export JSON Canonique pour Systèmes Tiers",
      "Canonical JSON Export for Downstream Audit",
      "Le même snapshot est exporté en JSON canonique prêt pour un archivage réglementaire.",
      "The same snapshot exports to canonical JSON ready for regulatory archiving.",
      2_600,
    );

    // 5. Re-export Markdown du même snapshot #1 -> prouver la fidélité déterministe octet pour octet
    await expect(exportBtn).toBeEnabled({ timeout: 15_000 });
    await exportFmt.selectOption("markdown");
    const [md2Resp] = await Promise.all([
      page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/ExportReport") && r.request().method() === "POST",
        { timeout: 25_000 },
      ),
      exportBtn.click(),
    ]);
    expect(md2Resp.status()).toBe(200);
    const md2Receipt = (await md2Resp.json()) as { result_ref?: string };
    const md2Ref = md2Receipt.result_ref ?? "";
    expect(md2Ref.startsWith("export:")).toBe(true);
    expect(md2Ref).not.toBe(md1Ref);
    const md2Env = await readExportArtifact(page, projectId, md2Ref);
    const md2Sha = md2Env.manifest_files?.[0]?.sha256 ?? "";
    expect(md2Sha).toBe(md1Sha);
    expect(md2Env.report_content).toBe(md1Env.report_content);
    expect(md2Env.as_of_sequence).toBe(md1Env.as_of_sequence);

    await studio.narrate(
      page,
      "Fidélité du Re-Export Prouvée Octet pour Octet",
      "Byte-for-Byte Re-Export Fidelity Proven",
      "Un second export Markdown produit la même empreinte SHA-256 exacte : zéro dérive.",
      "A second Markdown export yields the exact same SHA-256 digest with zero drift.",
      2_800,
    );

    // 6. Créer un second rapport scellé #2 puis comparer Structuré (`CompareReports`)
    const [snap2Resp] = await Promise.all([
      page.waitForResponse(
        (r) =>
          r.url().includes("/api/v1/command/CreateReportSnapshot") &&
          r.request().method() === "POST",
        { timeout: 25_000 },
      ),
      createBtn.click(),
    ]);
    expect(snap2Resp.status()).toBe(200);
    const snap2Receipt = (await snap2Resp.json()) as { aggregate_id?: string };
    const reportId2 = snap2Receipt.aggregate_id ?? "";
    expect(reportId2.length).toBeGreaterThan(10);
    expect(reportId2).not.toBe(reportId1);

    const compareSummary = reportsPanel
      .locator("details > summary", { hasText: /Comparer avec un autre rapport/i })
      .first();
    await expect(compareSummary).toBeVisible({ timeout: 15_000 });
    await compareSummary.click();

    const compareCombo = reportsPanel.getByRole("combobox", { name: "Rapport de comparaison" });
    await expect(compareCombo).toBeVisible({ timeout: 10_000 });
    await compareCombo.click();
    await page.keyboard.press("ArrowDown");
    const firstCandidate = page.getByRole("option", { name: /Rapport du projet/i }).first();
    await expect(firstCandidate).toBeVisible({ timeout: 10_000 });
    await firstCandidate.click();

    const compareResults = reportsPanel.locator(
      'section[aria-label="Résultats de la comparaison"]',
    );
    await expect(compareResults).toBeVisible({ timeout: 15_000 });
    await expect(compareResults).toContainText(/section/i, { timeout: 15_000 });

    const repairSummary = reportsPanel
      .locator("details > summary", { hasText: /Réparation d[’']automatisation/i })
      .first();
    await expect(repairSummary).toBeVisible({ timeout: 10_000 });
    await repairSummary.click();

    await studio.narrate(
      page,
      "Comparaison Structurée Entre Deux Instantanés",
      "Structured Diff Between Two Snapshots",
      "CompareReports confronte les deux instantanés par section avec un bilan clair.",
      "CompareReports compares both snapshots by section with a clear summary.",
      2_800,
    );

    // 7. Persistance F5 + sondes Layer 3
    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);
    await selectAndVerifyProjectInTopBar(page, projectName);
    await navigateSpace(page, /^Rapports$/i);
    await expect(reportsPanel.locator(".catalog-list .catalog-row").first()).toBeVisible({
      timeout: 15_000,
    });
    const reportRowCountAfterF5 = await reportsPanel.locator(".catalog-list .catalog-row").count();
    expect(reportRowCountAfterF5).toBeGreaterThanOrEqual(2);

    await studio.narrate(
      page,
      "Persistance F5 & Traçabilité Zéro Secret",
      "F5 Persistence & Zero-Secret Traceability",
      "Après F5, les deux rapports scellés et leurs exports restent archivés sans aucun secret.",
      "After F5, both sealed reports and their exports remain archived with zero leaks.",
      2_400,
    );

    const listedReports = execUnleashOpQuery(profile, "ListReports", ["--project", projectId]);
    const listedText = JSON.stringify(listedReports);
    expect(listedText).toContain(reportId1);
    expect(listedText).toContain(reportId2);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    const vlogs = queryVictoriaLogsWithRetry(
      profile,
      `cluster_env:="${profile.env}" kubernetes.pod_namespace:="${profile.namespace}" _time:15m`,
      1,
      15,
    );
    expect(vlogs.secretLeaks).toBe(0);

    studio.recordProbe({
      action: "sealed_reports_export_md_json_reexport_fidelity_compare",
      layer1_front:
        "ReportsSpace: CreateReportSnapshot #1, Export MD, Export JSON, Re-export MD, Create #2, CompareReports & F5",
      layer2_backend_http_sse: {
        reportId1,
        reportId2,
        md1Ref,
        md2Ref,
        jsonRef,
        md1Sha,
        md2Sha,
        jsonSha,
      },
      layer3_external_persistent: {
        projectId,
        reexportByteForByteIdentical:
          md1Sha === md2Sha && md1Env.report_content === md2Env.report_content,
        secretsRedactedOnAllExports:
          md1Env.secrets_redacted === true &&
          md2Env.secrets_redacted === true &&
          jsonEnv.secrets_redacted === true,
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
        vlogsSecretLeaks: vlogs.secretLeaks,
      },
      layer4_ui_return: {
        compareResultsVisible: true,
        reportRowCountAfterF5,
      },
      layer5_persistence_f5_and_2nd_session: {
        bothSealedReportsPersistedAfterF5: reportRowCountAfterF5 >= 2,
      },
    });

    await studio.finalize([
      `Film 14 PASS (${profile.campaign}) : rapports scellés #1/#2, exports MD+JSON, re-export MD fidèle (${md1Sha}), CompareReports, F5 & 0 secret VictoriaLogs.`,
    ]);
  });
});
