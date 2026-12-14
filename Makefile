# SPDX-License-Identifier: Apache-2.0
# Makefile d'orchestration locale OVPT Unleash (« Prise en main en 5 min »).
# Ne porte aucune logique métier : délègue exclusivement aux binaires Unleash, Compose et kubectl.

SHELL := /bin/sh
.DEFAULT_GOAL := help

# Variables surchargables
DATA_ROOT       ?= $(HOME)/.unleash-dev
WEB_PORT        ?= 7432
DOCKER_WEB_PORT ?= 17433
PROFILE         ?= debug
LEVEL           ?= simple
SERVICE         ?= all
RESET           ?= 0
REBUILD         ?= 0
CONFIRM         ?= 0
OVTP_OPS_DIR    ?= ../ovtp-ops
AI_GUARD_DIR    ?= ../ai-guard

MAKE_ENV = DATA_ROOT="$(DATA_ROOT)" WEB_PORT="$(WEB_PORT)" DOCKER_WEB_PORT="$(DOCKER_WEB_PORT)" \
           PROFILE="$(PROFILE)" LEVEL="$(LEVEL)" SERVICE="$(SERVICE)" RESET="$(RESET)" \
           REBUILD="$(REBUILD)" CONFIRM="$(CONFIRM)" OVTP_OPS_DIR="$(OVTP_OPS_DIR)" \
           AI_GUARD_DIR="$(AI_GUARD_DIR)" REPO_ROOT="$(CURDIR)" PYTHONDONTWRITEBYTECODE="1"

.PHONY: help doctor build seed quickstart \
        up up-tui up-web-docker up-oidc up-mysql up-nats up-guard up-k8s-dev k8s-dry-run \
        demo demo-workflow test-quick test-extensions \
        example-01-first-project example-02-workflow-simple example-03-workflow-intermediate \
        example-04-workflow-complete example-05-automation example-06-providers \
        example-07-web-oidc example-08-ai-guard examples-check examples-all \
        status logs backup down down-all reset

help: ## Affiche l'aide groupée (1 écran)
	@echo "OVPT Unleash — Démarrage en 5 min & Exploitation"
	@echo "Variables : DATA_ROOT=$(DATA_ROOT) WEB_PORT=$(WEB_PORT) PROFILE=$(PROFILE) LEVEL=$(LEVEL)"
	@echo ""
	@echo "1. Démarrage express (5 min) :"
	@echo "  make doctor         Vérifie outils, ports, caches et prérequis"
	@echo "  make build          Compile binaires Rust (PROFILE=debug|release) + UI Web"
	@echo "  make seed           Amorce SQLite dans DATA_ROOT (RESET=1 pour recréer)"
	@echo "  make quickstart     Enchaîne build/seed + démarre daemon & Web UI + smoke check"
	@echo ""
	@echo "2. Modes de déploiement :"
	@echo "  make up             Démarre unleashd + unleash-web local (127.0.0.1:$(WEB_PORT))"
	@echo "  make up-tui         Démarre unleashd et ouvre la TUI Ratatui"
	@echo "  make up-web-docker  Démarre la stack Web SQLite Docker (127.0.0.1:$(DOCKER_WEB_PORT))"
	@echo "  make up-oidc        Démarre la stack OIDC Keycloak (requiert OVTP_OPS_DIR)"
	@echo "  make up-mysql       Affiche frontière ADR-21 & valide barrière MySQL V1"
	@echo "  make up-nats        Démarre SSE /api/v1/events & qualifie ADR-26 worker-missions.v2"
	@echo "  make up-guard       Lance Unleash sous garde GuardPort v1.1 (allow/deny/approval_v1)"
	@echo "  make k8s-dry-run    Valide manifests Kustomize dev/qa (--dry-run=server si KUBECONFIG)"
	@echo "  make up-k8s-dev     Déploie overlay DEV sur Kubernetes (requiert KUBECONFIG)"
	@echo ""
	@echo "3. Exemples, Démos & Vérifications :"
	@echo "  make demo           Parcours guidé projet -> mission -> workflow (+ LLM si clé env)"
	@echo "  make demo-workflow  Exécute un workflow LEVEL=simple|intermediate|complete|complex"
	@echo "  make test-quick     Smoke test < 30s (santé, projet, workflow dry-run, backup)"
	@echo "  make test-extensions  Exécute les 32 suites de tests par extensions + rapport consolidé"
	@echo "  make examples-check Valide la syntaxe et les pré-contrôles des 8 exemples"
	@echo "  make examples-all   Exécute réellement les 8 exemples (make example-<nom> unitaire)"
	@echo ""
	@echo "4. Exploitation, Logs & Nettoyage :"
	@echo "  make status         État daemon, unleash-web, ports et conteneurs Unleash"
	@echo "  make logs           Affiche les journaux (SERVICE=all|unleashd|unleash-web|compose)"
	@echo "  make backup         Déclenche une sauvegarde durable via CLI"
	@echo "  make down           Arrête proprement unleash-web et unleashd"
	@echo "  make down-all       Arrête les processus locaux + conteneurs compose.local.yaml"
	@echo "  make reset CONFIRM=1  Purge DATA_ROOT et volumes unleash-local uniquement"

doctor:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/doctor.sh"

build:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/build.sh" all

seed:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/daemon.sh" seed

quickstart:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/daemon.sh" quickstart

up:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/daemon.sh" up

up-tui:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/daemon.sh" up-tui

up-web-docker:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/modes.sh" up-web-docker

up-oidc:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/modes.sh" up-oidc

up-mysql:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/modes.sh" up-mysql

up-nats:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/modes.sh" up-nats

up-guard:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/modes.sh" up-guard

k8s-dry-run:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/modes.sh" k8s-dry-run

up-k8s-dev:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/modes.sh" up-k8s-dev

demo:
	@$(MAKE_ENV) python3 -B "$(CURDIR)/tools/make/demo.py" --level "$(LEVEL)" --full

demo-workflow:
	@$(MAKE_ENV) python3 -B "$(CURDIR)/tools/make/demo.py" --level "$(LEVEL)"

test-quick:
	@$(MAKE_ENV) python3 -B "$(CURDIR)/tools/make/test_quick.py"

test-extensions:
	@$(MAKE_ENV) python3 -B "$(CURDIR)/tools/e2e/run_extensions_test_suite.py" $(if $(ONLY),--only "$(ONLY)",)

example-01-first-project:
	@$(MAKE_ENV) sh "$(CURDIR)/examples/01-first-project-and-mission/run.sh"

example-02-workflow-simple:
	@$(MAKE_ENV) sh "$(CURDIR)/examples/02-workflow-simple/run.sh"

example-03-workflow-intermediate:
	@$(MAKE_ENV) sh "$(CURDIR)/examples/03-workflow-intermediate-branching/run.sh"

example-04-workflow-complete:
	@$(MAKE_ENV) sh "$(CURDIR)/examples/04-workflow-complete-multi-agents/run.sh"

example-05-automation:
	@$(MAKE_ENV) sh "$(CURDIR)/examples/05-automation-and-schedules/run.sh"

example-06-providers:
	@$(MAKE_ENV) sh "$(CURDIR)/examples/06-providers-configuration/run.sh"

example-07-web-oidc:
	@$(MAKE_ENV) sh "$(CURDIR)/examples/07-web-ui-and-oidc/run.sh"

example-08-ai-guard:
	@$(MAKE_ENV) sh "$(CURDIR)/examples/08-unleash-with-ai-guard/run.sh"

examples-check:
	@for s in "$(CURDIR)"/examples/*/run.sh; do \
		echo "[examples-check] $$s --check"; \
		$(MAKE_ENV) sh "$$s" --check || exit 1; \
	done

examples-all: example-01-first-project example-02-workflow-simple example-03-workflow-intermediate \
              example-04-workflow-complete example-05-automation example-06-providers \
              example-07-web-oidc example-08-ai-guard
	@echo "[examples-all] 8/8 exemples exécutés avec succès."

status:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/daemon.sh" status

logs:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/daemon.sh" logs

backup:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/daemon.sh" backup

down:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/daemon.sh" down

down-all:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/daemon.sh" down-all

reset:
	@$(MAKE_ENV) sh "$(CURDIR)/tools/make/daemon.sh" reset
