---
id: US-WTL-013
title: "El desarrollador lanza un agente de Claude Code en un worktree nuevo, con la skill de GitRaptor disponible, con una sola orden"
type: us
status: ready
priority: high
milestone: M3
blocked_by:
  - US-WTL-001
  - US-MCP-020
created: 2026-11-10
updated: 2026-12-02
feature: worktree-lifecycle
related:
  context:
    - CTX-WTL-001
  business:
    - BRD-GRP-001
  adrs:
    - ADR-GRP-012
    - ADR-GRD-007
  stories:
    - US-WTL-001
    - US-MCP-019
    - US-MCP-020
    - US-MCP-021
    - US-CKP-018
  rules:
    - BR-WTL-004
    - BR-WTL-005
    - BR-WTL-016
  specs:
    - DS-US-WTL-013
ado:
  id: null
  url: null
tags:
  - worktree-lifecycle
  - raptor-new
  - lanzar-agente
  - skill
  - must
---

# US-WTL-013: El desarrollador lanza un agente de Claude Code en un worktree nuevo, con la skill de GitRaptor disponible, con una sola orden

## Descripción

**Como** desarrollador orquestador, **quiero** que `raptor new <rama> --agent claude -- "tarea"` cree el worktree (US-WTL-001), deje la skill de GitRaptor para agentes disponible para el agente y lance Claude Code con la tarea, **para** sumar un agente a la flota con una sola orden, sin juntar Orca, worktrunk y pasos a mano.

**Valor**: BR-07 (Must). Segunda mitad de la antigua US-WTL-001 (partida el 2026-11-10). En la app, la misma acción es «Nuevo agente». GitRaptor lanza el agente **una sola vez y a petición explícita del humano**, según la enmienda de BRD-GRP-001 § 6.4 (2026-11-10); nunca a petición de un agente ni por el MCP (BR-WTL-004, NFR-02). Solo Claude Code (D2).

## Criterios de Aceptación

**Escenario: Una orden crea el worktree, deja la skill disponible y lanza el agente**

Dado un repo con semilla vigente y un `.worktreeinclude` que lista `target/`
Cuando el desarrollador ejecuta `raptor new feat-login --agent claude -- "añade el login"`
Entonces existe el worktree "feat-login" con su copia (US-WTL-001)
  Y la skill de GitRaptor para agentes está disponible para Claude Code en ese worktree
  Y Claude Code trabaja en "feat-login" con la tarea "añade el login"
  Y la flota muestra a Claude Code en "feat-login"

**Escenario: Un agente no puede lanzar otro agente**

Dado un agente conectado por el MCP o ejecutando la CLI desde su sesión
Cuando pide `raptor new feat-x --agent claude -- "tarea"`
Entonces la petición se rechaza y queda auditada, y no se crea ni se lanza nada
  Y crear el worktree sin lanzar agente (US-MCP-019) sigue disponible para él como hasta ahora

**Escenario: Agente sin soporte completo**

Dado que el MVP solo lanza Claude Code
Cuando el desarrollador ejecuta `raptor new feat-d --agent codex -- "tarea"`
Entonces el worktree "feat-d" se crea con su copia, ningún agente se lanza y GitRaptor muestra la orden para lanzar Codex en "feat-d"

**Escenario: Claude Code no arranca**

Dado que Claude Code no está instalado o no arranca
Cuando el desarrollador ejecuta `raptor new feat-f --agent claude -- "tarea"`
Entonces el worktree "feat-f" queda creado, GitRaptor informa que el agente no se lanzó y muestra la orden para lanzarlo a mano

**Escenario: Un solo lanzamiento**

Dado el agente ya lanzado en "feat-login"
Cuando el agente termina o se cuelga
Entonces GitRaptor no lo relanza ni le envía otro prompt

**Escenario: Repetir el lanzamiento no reescribe la skill ni lanza en un worktree existente**

Dado la skill de la versión actual ya guardada por un lanzamiento anterior
Cuando el desarrollador lanza otro agente en otro worktree nuevo
Entonces no se reescribe la skill
  Y repetir el lanzamiento en un worktree ya existente no lanza nada

**Escenario: El worktree lanzado no lleva nada de la skill**

Dado un worktree lanzado con la skill
Entonces es idéntico al creado sin `--agent`: no hay nada que quitar

## Criterios de Certificación

- Verificar que desde un agente simulado (CLI, JSON-RPC directo y MCP) `raptor new --agent` se rechaza y no lanza ningún proceso · *(método: prueba automatizada)*.
- Verificar que el worktree lanzado con `--agent claude` es idéntico, archivo a archivo e incluidos los ignorados, al creado sin `--agent` · *(método: prueba automatizada)*.
- Validar la orden completa (copia, skill disponible para el agente y agente) en un repo real de macOS · *(método: demo en dogfooding)*.

## Requisitos Técnicos

**Dev Spec (2026-12-02):** [`dev-specs/US-WTL-013-lanzar-agente-e-instalar-skill.md`](../dev-specs/US-WTL-013-lanzar-agente-e-instalar-skill.md) — `DS-US-WTL-013` (status: spec-ready). Cierra los seis puntos de abajo en sus decisiones D1 a D6: la skill la deja el daemon en el perfil y Claude Code la carga con `--add-dir`, sin escribir en el worktree; no hay orden para quitarla; `raptor` se reemplaza por `claude` (`exec`); la tarea solo viaja en el argv de `raptor` y en el de `claude`; Codex recibe la orden impresa sin la tarea. Lectura de los escenarios 6 y 7 y de repetir el lanzamiento: validada por PO (2026-12-02); escenarios y BR-WTL-005 reescritos el mismo día.

_Puntos que estaban abiertos (2026-11-21), cerrados por la Dev Spec:_ (1) quién instala la skill en M3 (confirmar que el instalador de DS-US-MCP-020, `raptor agent guide`, sirve por worktree con marca de versión y hash); (2) la orden para «quitar la skill»; (3) dónde se escribe y cómo no la commitea el agente (`info/exclude`); (4) cómo se lanza `claude` (reemplazo de proceso, primer plano u otra terminal); (5) cómo se pasa la tarea sin dejarla en logs ni en la tabla de procesos (privacidad de ADR-GRP-012); (6) el texto con la orden para lanzar Codex. Además espera a US-WTL-001 y a US-MCP-023 en `main`.

_Notas previas:_ Operación reservada según la Enmienda 2026-11-10 de ADR-GRD-007 (un agente no puede lanzarla). La skill es la de US-MCP-020 (texto y marca de versión de US-MCP-020; P-MCP-39).

## Diseño

- **Diseño (flujo/UX):** Pendiente de diseño (CLI y «Nuevo agente» en la app).
- **Dev Spec:** [`dev-specs/US-WTL-013-lanzar-agente-e-instalar-skill.md`](../dev-specs/US-WTL-013-lanzar-agente-e-instalar-skill.md) — `DS-US-WTL-013` (status: spec-ready). Cubre la CLI; «Nuevo agente» en la app queda fuera de alcance.

## Dependencias

- **De User Stories**: Requiere **US-WTL-001** (worktree con copia) y **US-MCP-020** (la guía y su fuente embebida). Relacionado US-MCP-019, US-MCP-021 (deja la skill de forma durable en el repo; `raptor new` no escribe en él), US-CKP-018 (preparar sin lanzar). Bloquea US-WTL-004.
- **Enmiendas**: BRD-GRP-001 § 6.4 y ADR-GRD-007, aplicadas el 2026-11-10.
- **Cross-cutting / transversales**: cómo se pasa la tarea al agente sin guardarla ni mostrarla en el log (privacidad de ADR-GRP-012): transversal (lo define el Arquitecto).
