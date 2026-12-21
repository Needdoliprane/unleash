# Contribuer à OVPT Unleash

Merci de votre intérêt. Le dépôt contient le dossier de conception de référence (`.claude/`) et le code Rust du produit.

## Avant de coder

1. Lire [`AGENTS.md`](AGENTS.md) : ordre de lecture, autorités documentaires, invariants et règles.
2. Lire la feature concernée dans `.claude/features/` (exigences, conception, interfaces, acceptation, tests).
3. Appliquer [les règles Rust](.claude/rules/rust.md), [les règles de test](.claude/rules/testing.md) et, si un contrat change, [les règles du dossier](.claude/rules/design-dossier.md).
4. Pour développer ou recetter la GUI, la TUI ou la CLI, amorcer une [base de développement](README.md#base-de-développement) plutôt que de peupler une base à la main.

## Proposer un changement

- Une branche par changement, commits au format [Conventional Commits](https://www.conventionalcommits.org/fr/) citant les exigences (`REQ-…`).
- Les gates de la [définition de terminé](.claude/dev/definition-of-done.md) doivent passer : fmt, clippy `-D warnings`, tests, doc, cargo-deny, validation du dossier.
- Quand le poste n'exécute pas Rust nativement, passer ces contrôles par le [banc Docker](tools/bench/README.md) : image reproductible, conteneur sans réseau, un journal par contrôle. Un contrôle non exécuté est signalé comme tel, jamais annoncé passé.
- Un changement de contrat met à jour le dossier `.claude/` dans le même changement et passe `python3 tools/design-package/validate.py .`.
- Les contributions sont acceptées sous la licence Apache-2.0 du projet (section 5 de la licence). La mention `Signed-off-by` est facultative.

## Assembler un paquet source candidat

L’export Git de cette révision inclut le dossier R7 et les preuves versionnées de qualification. Le suivi de travail sous `.claude/state/` se consulte dans le dépôt.

Utiliser le SHA complet du commit et un répertoire de métadonnées préparé pour ce SHA. Ce répertoire contient `sbom.source-candidate.cdx.json`, `THIRD-PARTY-LICENSES.candidate` et `source-lock-graph.json`. Choisir un chemin de sortie neuf dont le répertoire parent existe.

Le générateur de métadonnées renseigne ce SHA dans `metadata.component.version` du SBOM CycloneDX, dans le champ `commit` du graphe et en première ligne des notices sous la forme `OVPT Unleash source candidate <SHA>`. La table `lock_sha256` du graphe contient le chemin relatif et l’empreinte de chaque `Cargo.lock` et `pnpm-lock.yaml` archivé. Utiliser les métadonnées préparées pour l’artefact selon [EXT-OSS](.claude/plans/readiness-checklist.md#gates-de-dépendances-et-plateformes-obligatoires-de-v1).

Depuis un checkout du dépôt, avec Python 3.9 ou supérieur, lancer la commande suivante.

```sh
python3 tools/source-package.py "$commit" "$output" --inputs "$metadata"
```

Après une sortie 0, utiliser `source-package-receipt.json` pour vérifier l’empreinte de l’archive. Le reçu lie le SHA du commit à cette empreinte et à celles des verrous et des pièces embarquées. La construction du produit et la qualification de distribution suivent la [checklist V1](.claude/plans/readiness-checklist.md).

## Marques

Le code est sous Apache-2.0 ; les noms « OVPT » et « OVPT Unleash » et leurs logos ne sont pas concédés par cette licence (section 6 Apache-2.0). Un fork redistribué doit porter un autre nom et ne pas laisser croire à une distribution officielle. Voir [`docs/TRADEMARKS.md`](docs/TRADEMARKS.md) pour la clause complète de non-affiliation (notamment vis-à-vis d'Unleash AS / `getunleash.io`) et le statut de vérification d'antériorité (`COMP-008` / `EXT-OSS`).
