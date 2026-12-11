# Intégration AI-Guard (`GuardPort v1.1` / `approval_v1`) & Worker Zero-Secret

AI-Guard forme avec Unleash une frontière de contrôle fail-closed sur les effets externes (sauvegardes, exécutions, connecteurs, écritures hors périmètre) grâce au contrat versionné **`GuardPort v1.1` (`unleash.guard_mapping.approval_v1`)**.

## 1. Architecture et canal sécurisé

- **Transport** : HTTPS TLS 1.2+ avec authentification mutuelle (**`https_mtls`**) et signature canonique **HMAC-SHA256** (RFC 8785) sur chaque réponse `/v1/health`, `/v1/capabilities` et `/v1/evaluate`.
- **Zéro redirection / zéro proxy implicite** : `HttpGuardAdapter` désactive redirections, proxies et retries automatiques sur effet incertain.
- **Modes `ConfigureGuard`** :
  - `broker_only` : courtier interne seul sans Guard externe.
  - `guard_optional` : Guard externe avec repli pré-autorisé explicite.
  - `guard_required` : fail-closed total — aucune action sensible ne s'exécute si AI-Guard est indisponible ou sa référence secrète révoquée.

## 2. Les 3 décisions & boucle d'approbation humaine (`approval_v1`)

```mermaid
sequenceDiagram
    participant Op as Opérateur / Workflow
    participant U as unleashd (ActionBroker)
    participant G as AI-Guard (POST /v1/evaluate)

    Op->>U: RequestBackup / Action externe
    U->>G: Intention + digest + contexte (mTLS + HMAC)
    alt allow
        G-->>U: decision=allow
        U-->>Op: Action exécutée (completed)
    else deny
        G-->>U: decision=deny
        U-->>Op: Refus fail-closed
    else require_approval (approval_v1)
        G-->>U: decision=require_approval + approval_request_id
        U-->>Op: État claimed / approval_required (InspectRecovery)
        Op->>U: ResolveActionApproval(approve, payload_digest)
        U-->>Op: Reprise sécurisée -> completed (observed_success)
    end
```

![Approbation humaine GuardPort v1.1 dans l'interface Web](assets/guardport-human-approval.png)

## 3. Tester immédiatement la boucle complète (`make up-guard`)

```sh
make up-guard
# ou
make example-08-ai-guard
```

[`examples/08-unleash-with-ai-guard/run.sh`](../examples/08-unleash-with-ai-guard/run.sh) démarre un serveur `GuardPort v1.1` mTLS + HMAC complet (`tools/make/guard_mock.py`), configure `unleashd` avec `guard_required`, puis vérifie successivement :
1. `ReadGuardHealth` → `healthy` ;
2. `allow` → sauvegarde immédiate `completed` ;
3. `deny` → blocage ;
4. `require_approval` → attente durable → `ResolveActionApproval(approve)` → `observed_success` ;
5. Kill-switch `RevokeSecretReference` → blocage immédiat de toute nouvelle action.

## 4. Mode Worker opt-in Zero-Secret (`ADR-25`)

Lorsqu'Unleash est lancé en mode worker confiné (`unleash worker {bootstrap,claim-start,run,resume,pair}`), **aucune clé LLM ni jeton OAuth** ne réside dans le pod worker :
- les appels modèles passent par le relais mTLS `C14` (`worker-missions.v2`) ;
- sur `require_approval`, le worker dépose un checkpoint durable et libère immédiatement son pod avant reprise sur un autre pod après approbation humaine (`--pod-uid`, `--checkpoint-digest`).
