# Critique Visuelle Autonome & Revue UX (`DEMO_UX_REVIEW` — `g0033`)

- **Portée** : ensemble des espaces, onglets, modales et états (`peuplé`, `vide`, `26 étapes`, `GuardPort approval_v1`) d'OVPT Unleash (`apps/gui-renderer`).
- **Résolutions auditées** : Desktop `1440×900` (`23` captures) + Mobile `390×844` (`17` captures), soit **`40` captures AVANT** vs **`40` captures APRÈS** produites par `apps/gui-renderer/e2e/demos/captureAuditScreens.ts` contre un daemon `unleashd` réel amorcé par `tools/e2e/run-demo-suite.sh`.
- **Méthode** :
  1. Inspection visuelle directe de chaque PNG AVANT et APRÈS via `read_file`.
  2. Contrôle DOM automatisé (`audit-metrics.json`) : débordement horizontal (`overflowPx`), UUID exposés en façade (`frontUuids`), jetons techniques bruts (`state:*`, `not dispatched`, `healthy`, `succeeded`, etc.), blocs vides surdimensionnés (`largeSparseBlocks`).
  3. Vérification de conformité CSS/DOM Baseline (`modern-web-guidance` : `@supports (align-content: safe center)`, `:focus-visible`, `<details>` accessible, zéro style inline sous CSP strict).

---

## Synthèse exécutive

| Indicateur | État AVANT | État APRÈS |
| --- | --- | --- |
| Captures desktop `1440×900` + mobile `390×844` | `40` | `40` |
| Débordements horizontaux (`overflowPx > 0`) | `0` | `0` |
| UUID bruts / empreintes hex visibles en façade | `4` écrans (`12b`, `03b/e`, `05`, `12a`) | **`0`** |
| États/jetons anglais ou techniques bruts en façade | `5` (`state:approval_required`, `not dispatched`, `healthy`, `succeeded`, `Vérification disponible`) | **`0`** |
| Chevauchement bouton flottant sur CTA primaires | Présent (`Inspecter la sélection` en `position: fixed`) | **Corrigé** (`0` chevauchement) |
| Cohérence compteurs modèles (`Vue d'ensemble` vs `Modèles IA` vs `Chat`) | `0/0` puis `0/4` vs `2/4`, Chat `À qualifier` | **`2/4 modèles prêts` + Chat `Prêt`** |

---

## Journal structuré : Avant → Constat critique → Correctif → Après

### 1. File d'approbations GuardPort v1.1 (`Settings → Sécurité & Garde`) — P0

- **Avant (`before/desktop/12b-settings-guard-approval.png`, `g0032/08/05`)** :
  - Titre de carte brut : `state:approval_required`.
  - Ligne secondaire affichant `Périmètre: 00c4b78b-51c2-486d-9d57-81b47831145f · not dispatched`.
  - Santé du service Guard affichée en anglais brut : `healthy`.
  - Bordure bleue de focus parasite sur `.settings-tabpanel` lors des clics souris.
- **Constat critique** : exposition d'UUID et de codes internes d'état machine à un utilisateur humain ; illisible et contraire à l'exigence zéro-UUID en façade.
- **Correctif** :
  - `apps/gui-renderer/src/spaces/shared.tsx` : enrichissement de `formatEnumLabel` (`not_dispatched`, `healthy`, `unhealthy`, `unavailable`, `unknown_after_send`, `in_flight`, `awaiting_human`, `awaiting_approval`, `cancel_requested`) + helpers `formatApprovalReason` et `formatApprovalScope` (`global` → `Portée globale`, UUID → `Opération protégée (périmètre vérifié)`).
  - `apps/gui-renderer/src/spaces/settings/GuardSettings.tsx` : libellés humains `Validation humaine requise` / `Portée globale · En attente d'envoi`, rangement de l'UUID brut exclusivement dans `<TechnicalDetails>` replié (`Périmètre technique`), tout en conservant `approvalScope` exact dans le payload de commande `ResolveActionApproval`.
  - `apps/gui-renderer/src/styles/settings-terminals.css` : `.settings-tabpanel:focus:not(:focus-visible) { outline: none; }` (focus clavier préservé).
- **Après (`after/desktop/12b-settings-guard-approval.png`, `after/mobile/12b-settings-guard.png`)** : carte lisible à 100 % en français humain (`Validation humaine requise`, `Portée globale · En attente d'envoi`, `Opérationnel`), aucun UUID en façade, zéro anneau bleu parasite au clic.

### 2. Bouton flottant `Inspecter la sélection` masquant les actions primaires — P1

- **Avant (`before/desktop/01-chat-populated.png`, `04-missions.png`, `12a-settings-models.png`)** : `.inspector-disclosure` était positionné en `position: fixed; bottom: 20px; right: 20px; z-index: 25`, venant recouvrir `Envoyer ↑` dans `Poser une question`, `Voir le journal` dans `Missions`, et les actions bas de page dans `Paramètres`.
- **Constat critique** : occlusion visuelle et gêne au clic sur les boutons en bas à droite à `1440×900`.
- **Correctif** (`apps/gui-renderer/src/styles/ui2026.css`) : sortie du mode `position: fixed` lorsque fermé (placé proprement en fin de flux `grid-column: 2; justify-self: end; margin: var(--space-3) var(--space-5) var(--space-4) 0;`), tout en conservant `.inspector-disclosure[open]` en tiroir latéral droit fixe lorsqu'il est ouvert explicitement.
- **Après (`after/desktop/01-chat-populated.png`, `05-agents.png`, `07-terminals.png`)** : `Envoyer ↑` et `Voir le journal` intégralement dégagés sur toute la largeur ; tiroir fonctionnel à la demande.

### 3. Cohérence de qualification des modèles (`Vue d'ensemble` & `ChatModelPicker`) — P1

- **Avant (`before/desktop/02-overview.png`, premier passage `after/desktop/02-overview.png`, `before/mobile/01-chat.png`)** :
  - `OverviewSpace` n'interrogeait pas `project_id: null` pour `ListProviderProfiles` (`0/0 modèles prêts`), puis sous-estimait (`0/4 modèles prêts`) car `ListProviderProfiles` porte la politique statique (`qualification: "required"`) tandis que la qualification réelle observée (`generation_observed` / `generation_probe` `succeeded`) provient de `GetProviderProfile`.
  - En conséquence, `Vue d'ensemble` gardait `Démarrer en 3 étapes` bloqué à l'étape 1 et affichait `0/4 modèles prêts` alors que `Paramètres → Modèles IA` affichait `2 / 4 profils qualifiés`.
  - Dans `Poser une question`, la pilule `gpt-4o-mini` affichait `À qualifier` alors que des générations réelles avaient déjà réussi.
- **Constat critique** : contradiction visible entre 3 écrans sur le même jeu de profils.
- **Correctif** :
  - `apps/gui-renderer/src/ipc/providerProfileViews.ts` : ajout de `isProfileDetailQualified(detail)` (facteur unique partagé vérifiant `qualification === "qualified" | "ready"`, `observations` `generation_observed` réussie ou `latestProbeOutcome` `generation_probe` `succeeded`).
  - `apps/gui-renderer/src/spaces/OverviewSpace.tsx` : fusion des profils utilisateur (`project_id: null`) et projet, interrogation parallèle sûre de `GetProviderProfile` pour les profils en politique `required`, synchronisation exacte du badge (`2/4 modèles prêts`) et repli automatique de `Démarrer en 3 étapes` dès qu'un modèle et un projet sont prêts.
  - `apps/gui-renderer/src/spaces/chat/ChatModelPicker.tsx` : utilisation de `isProfileDetailQualified(exact)` dans la pilule et la fiche modèle du sélecteur.
- **Après (`after/desktop/02-overview.png`, `after/mobile/02-overview.png`, `after/desktop/01-chat-populated.png`, `after/mobile/01-chat.png`)** : `Vue d'ensemble` affiche `2/4 modèles prêts` (concordant avec `2 / 4 profils qualifiés` en `12a`) et replie l'onboarding ; le sélecteur Chat affiche `gpt-4o-mini Prêt`.

### 4. Missions & Échanges : statut brut `succeeded` — P1

- **Avant (`before/desktop/04-missions.png` et `after` intermédiaire)** : le badge d'état de mission affichait `succeeded` en anglais brut à côté de `> Détails techniques de la mission`.
- **Constat critique** : état terminal non traduit en façade.
- **Correctif** (`apps/gui-renderer/src/spaces/shared.tsx`) : ajout de `succeeded: "Réussie"`, `failed: "Échouée"`, `cancelled: "Annulée"` dans `formatEnumLabel`.
- **Après (`after/desktop/04-missions.png`, `after/mobile/04-missions.png`)** : le badge affiche **`Réussie`**.

### 5. Workflows : hash 64 hex dans les sélecteurs, état vide sans action, alignement graphe — P1

- **Avant (`before/desktop/03b-workflows-drafts.png`, `03e-workflows-empty.png`)** :
  - Noms générés affichés sous forme `Wv auto <64hex>` / `Wv qual <64hex>`.
  - Onglet `Exécutions` vide sur un projet sans run affichait une boîte texte sans action en 1 clic.
  - Le canevas SVG pouvait coller au bord sur petits graphes.
- **Constat critique** : jargon cryptographique exposé dans les listes, cul-de-sac sur projet sans exécution.
- **Correctif** :
  - `apps/gui-renderer/src/components/workflows/workflowGraphModel.ts` : humanisation de `wv-auto-*` → `Automatisation déterministe` et `wv-qual-*` → `Qualification modèle`, tout en conservant `Référence <8>` sur les brouillons `wf.intent.*`.
  - `apps/gui-renderer/src/components/WorkflowRunPanel.tsx` & `WorkflowsSpace.tsx` : bouton d'action directe `Créer un workflow guidé` dans `EmptyState` lorsque aucune exécution n'existe.
  - `apps/gui-renderer/src/components/workflows/workflowGraph.css` : centrage sûr `@supports (align-content: safe center)` sur `.workflow-graph-canvas`.
- **Après (`after/desktop/03b-workflows-drafts.png`, `03c-workflows-26steps.png`, `03e-workflows-empty.png`)** : état vide guidé en 1 clic vers le wizard, zéro hash brut en façade, graphe 26 étapes lisible sans freeze.

### 6. Hiérarchie d'agents : `Rôle publié · <8hex>` — P1

- **Avant (`before/desktop/05-agents.png`)** : chaque nœud d'agent affichait `Rôle publié · 9d90bded` (tranche hexadécimale d'UUID).
- **Correctif** (`apps/gui-renderer/src/components/useRoleModelPolicy.ts`, `HierarchyDiagram.tsx`) : décodage de `role_id`/`id` et `version` depuis `GetRoleVersion` pour afficher `Rôle · orchestrateur-finops v1` / `Rôle · auditeur-finops v1`.
- **Après (`after/desktop/05-agents.png`)** : intitulés de rôles lisibles et hiérarchie `N+2 → N+1 → N` claire.

### 7. Graphique coûts modèles (`ModelCostComparisonChart`) & Connecteurs — P1

- **Avant (`before/desktop/12a-settings-models.png`, `10-connectors.png`)** :
  - Courbes identiques (`$1.2`) pour `gpt-4o-mini` et `claude-haiku-4-5-20251001` faute d'entrées explicites au catalogue, et étiquettes X tronquées.
  - Pilules de scopes dupliquées (`Autorisation spécifique au fournisseur` ×2) et bordure gauche de sélection rognée dans `.exploration-card .catalog-row`.
- **Correctif** :
  - `apps/gui-renderer/src/components/ui/modelCatalog.ts` & `ModelCostComparisonChart.tsx` : tarifs exacts (`gpt-4o-mini` `0.15/0.60`, `claude-haiku` `0.80/4.00`) + labels compacts (`Haiku 4.5`, `Qwen2.5 Coder`, `gpt-4o-mini`, `smollm2:135m`).
  - `apps/gui-renderer/src/spaces/{ConnectorSetup.tsx,ConnectorsSpace.tsx,explorationV2.css}` : libellés `read:catalog` / `read:finops`, déduplication de pilules et `padding-inline: var(--space-2)`.
- **Après (`after/desktop/12a-settings-models.png`, `10-connectors.png`, `after/mobile/10-connectors.png`)** : barres différenciées et étiquettes lisibles, cartes connecteurs alignées sans troncature.

### 8. Atelier Compétences (`StudioSpace`) & Responsive Mobile (`390×844`) — P2

- **Avant (`before/desktop/09-studio.png`)** : statut `validated` traduit par `"Vérification disponible"`.
- **Correctif** (`apps/gui-renderer/src/spaces/StudioSpace.tsx`) : `"Brouillon validé"`.
- **Après (`after/desktop/09-studio.png`, `after/mobile/01..12d`)** : toutes les captures mobiles `390×844` s'empilent en 1 colonne proprement, `overflowPx: 0` sur l'ensemble des `40/40` vues testées.

---

## Vérification exécutée

- **Gates Frontend** (`/Volumes/Home/MacStudioData/Caches/unleash-gui-renderer/apps/gui-renderer`) : `pnpm format:check`, `pnpm typecheck`, `pnpm lint --max-warnings 0`, `pnpm test` (**65/65 suites, 531/531 tests**), `pnpm build` — tous **exit 0**.
- **Capture DOM & visuelle APRÈS** : `./tools/e2e/run-demo-suite.sh --skip-build --audit-command "node --experimental-strip-types e2e/demos/captureAuditScreens.ts"` → `40/40` captures, `0` erreur dans `/tmp/g0033-ux-audit/after/audit-metrics.json`, inspection PNG confirmée sur desktop (`1440×900`) et mobile (`390×844`).
