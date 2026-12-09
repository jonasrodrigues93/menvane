<div align="center">

# Menvane

**Episódios de sessão para agentes de código.**

[English](README.md) · [Português](README.pt-BR.md)

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENCE.md)
[![Rust](https://img.shields.io/badge/built%20with-Rust-orange.svg)](https://www.rust-lang.org/)
[![Local first](https://img.shields.io/badge/local-first-green.svg)](docs/security-and-privacy.md)
[![Agents](https://img.shields.io/badge/agents-Claude%20Code%20%C2%B7%20Codex%20%C2%B7%20OpenCode%20%C2%B7%20Antigravity-lightgrey.svg)](#agentes-suportados)

</div>

O Menvane acompanha suas sessões com agentes de código e transforma cada tarefa em um episódio: título, objetivo, resumo e corpo. A próxima sessão no mesmo projeto começa com os episódios que importam, então a porta em que um serviço escuta, o comando que funciona e a armadilha já resolvida não precisam ser redescobertos.

- **Não é um log de conversa.** Guarda um episódio curto por tarefa (título, objetivo, resumo e corpo), não transcrições.
- **Não é uma busca que você precisa lembrar de fazer.** Os episódios recentes do projeto são oferecidos ao agente no início de cada sessão.
- **Não é um serviço na nuvem.** Tudo roda na sua máquina, e os modelos são os endpoints que você escolher.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/episodes_dark.png">
    <img alt="A tela de episódios do Menvane" src="docs/screenshots/episodes_light.png" width="860">
  </picture>
</p>
<p align="center"><em>Episódios aprendidos em sessões reais, cada um com seu objetivo e resumo.</em></p>

---

## Instalação

### Requisitos

- **Rust 1.98+** com Cargo (`mise install` usa a versão fixada em `mise.toml`).
- Um endpoint de **chat** compatível com OpenAI (`/v1/chat/completions`) para a extração.
- Um endpoint de **embeddings** compatível com OpenAI (`/v1/embeddings`) para a recuperação; recomenda-se o EmbeddingGemma 2.

O Menvane não inclui modelo. Um executor local como o `llama.cpp` mantém tudo na sua máquina; um provedor remoto também funciona.

### Modelo de embeddings: EmbeddingGemma 2

O Menvane é ajustado para o **EmbeddingGemma 2**. Os prefixos de tarefa padrão (`embedding_prefixes.*`) seguem o formato que esse modelo espera: `task: search result | query: ` para consultas e `title: {title} | text: {text}` para documentos. Com o llama.cpp, sirva-o com embeddings habilitados:

```bash
llama-server -m <caminho-do-embeddinggemma-2.gguf> --embedding --port 8081
```

Depois defina `embeddings.base_url = http://127.0.0.1:8081` e `embeddings.model = embeddinggemma-2`.

- **Outro modelo?** Ajuste ou limpe os prefixos em Settings conforme o formato dele, ou a qualidade da recuperação cai.
- **Trocar o modelo depois** invalida os vetores gravados; os episódios precisam ser indexados de novo.
- Cada requisição cabe no slot de 2.048 tokens do modelo: o Menvane corta o texto em 6.000 caracteres e tenta de novo mais curto em caso de HTTP 400.

### 1. Compilar e instalar

```bash
git clone git@github.com:jonasrodrigues93/menvane.git
cd menvane
scripts/install.sh          # cargo build --release e instala em ~/.local/bin/menvane
```

Garanta que `~/.local/bin` esteja no seu `PATH`.

### 2. Iniciar o daemon e apontar para os modelos

```bash
menvane daemon              # inicia o serviço local
menvane ui                  # abre http://127.0.0.1:7710/
```

Em **Settings**, preencha `chat.base_url` / `chat.model` e `embeddings.base_url` / `embeddings.model` (e `api_key`, se o endpoint exigir). As mudanças valem na hora, sem reiniciar. Depois verifique:

```bash
menvane doctor              # valida a configuração e alcança os dois endpoints
```

A configuração fica no banco SQLite em `~/.local/share/menvane/` (ou `$MENVANE_HOME`). Veja [Configuração](docs/configuration.md) para todos os campos.

### 3. Conectar os agentes

```bash
menvane connect claude-code # ou: codex, opencode, antigravity
```

Isso instala os hooks do agente. Opcionalmente, registre o servidor MCP para que os agentes pesquisem por conta própria.

### 4. Importar sessões antigas (opcional)

```bash
menvane import --since 30d --dry-run
menvane import --since 30d
```

A partir daqui, trabalhe normalmente. O Menvane captura as sessões em segundo plano, e a próxima sessão no mesmo projeto começa com o que foi aprendido.

---

## Como funciona

```text
hooks / transcrições ──▶ captura ──▶ turnos ──▶ cadeia ──▶ extração ──▶ índice ──▶ episódio
                                                                                     │
                                                   ┌─────────────────────────────────┤
                                                   ▼                                 ▼
                                      início de sessão / prompt          busca: CLI, MCP, UI
```

1. **Captura.** Os hooks do agente avisam o daemon, que lê as transcrições nativas de cada agente e grava eventos normalizados num banco SQLite local. Segredos são mascarados e caminhos do `.menvaneignore` são descartados antes de qualquer gravação.
2. **Turnos.** Os eventos são agrupados em turnos: um pedido do usuário até o próximo pedido, o fim da sessão ou um período de inatividade.
3. **Cadeia.** Uma chamada curta ao modelo decide se cada novo turno continua a tarefa anterior, para que uma tarefa espalhada em vários prompts vire uma unidade.
4. **Extração.** Quando a cadeia fecha, o modelo de chat escreve um episódio: título, objetivo, resumo e corpo em markdown. Cadeias triviais (sem chamadas de ferramenta, quase sem resposta) são ignoradas.
5. **Índice.** O objetivo e cada seção do corpo viram embeddings, e uma linha de texto completo é gravada, para que o episódio seja achado por significado e por termos exatos (caminhos, portas, nomes de erro).
6. **Entrega.** No início da sessão, o agente recebe um índice compacto dos episódios recentes do projeto. Quando um prompt corresponde de perto a um episódio passado, esse episódio é oferecido junto com o prompt. O agente pode abrir qualquer episódio por inteiro ou buscar os mais antigos pela CLI ou pelas ferramentas MCP.

Tudo é *fail-open*: se o daemon ou um endpoint de modelo estiver fora do ar, o agente segue sem o contexto extra. Detalhes em [Pipeline](docs/pipeline.md) e [Recuperação e entrega](docs/retrieval-and-delivery.md).

---

## Veja funcionando

No início da sessão o agente recebe um índice compacto do trabalho recente no projeto. Quando um prompt combina de perto com um episódio passado, esse episódio é oferecido junto com o prompt:

```text
<menvane-episodes>
[e-q54zxh] Per-session dedup in menvane delivery (2026-10-19 · menvane)
The session index is delivered once per session, at its start.
</menvane-episodes>

```

O agente pode abrir qualquer item por inteiro, ou buscar os mais antigos, pela CLI ou pelas ferramentas MCP. Se o daemon ou um endpoint de modelo estiver fora do ar, o agente segue sem o contexto extra.

---

## O que ele faz

| Recurso | O que você ganha |
|---|---|
| **Captura de sessões** | Eventos do Claude Code, Codex, OpenCode e Antigravity são gravados localmente. |
| **Episódios** | Cada tarefa vira um episódio com título, objetivo, resumo e corpo, para ver o que foi feito e por quê. |
| **Índice de início de sessão** | Os episódios mais recentes do projeto são oferecidos ao agente no início de cada sessão, dentro de um orçamento. |
| **Recuperação por prompt** | Um episódio só é oferecido junto com um prompt quando o conteúdo combina de perto com o pedido, então o contexto irrelevante fica de fora. |
| **Consciência de projeto** | O projeto é o repositório git (clones e worktrees compartilham a mesma chave) ou uma pasta marcada com um arquivo `.menvane.toml`. Pastas fora de qualquer projeto mantêm seus episódios para o host e a pasta. |
| **Episódios em ação** | A página de atividade mostra o que foi oferecido a cada prompt e a cada sessão, o que ficou de fora e por quê, e quais episódios o agente abriu. |
| **Busca** | Busque episódios por sentido e por termo exato, e turnos brutos, pela CLI, pela UI ou pelo servidor MCP. |
| **Importação** | Traga sessões antigas por intervalo de tempo, com simulação, filtros e parada segura. As importações são idempotentes. |
| **UI web** | Navegue e revise episódios e sessões, acompanhe o pipeline e edite configurações e prompts. |
| **Privacidade** | Apenas local, sem telemetria, segredos removidos antes de gravar e `.menvaneignore` para ignorar caminhos. |

### Marcando um projeto

Uma pasta pode marcar um projeto com um arquivo `.menvane.toml` que tenha uma tabela `[project]`. `id` é obrigatório e `name` é opcional. O marcador funciona sem git, e o marcador ou repositório mais próximo, subindo a partir da pasta, decide o projeto:

```toml
[project]
id = "homelab"
name = "Homelab"
```

### Agentes suportados

Claude Code · Codex · OpenCode · Antigravity. Remova os hooks de um agente quando quiser com `menvane disconnect <agente>`.

---

## Comandos comuns

```bash
menvane status                                   # o daemon está rodando?
menvane stop                                     # para o daemon

menvane import --since 7d --dry-run              # simula um período recente
menvane import --since 7d                        # importa esse período
menvane import --all                             # importa tudo

menvane search episodes "publish image"          # busca trabalhos passados
menvane search turn <turn-id> --start 0 --count 20
```

Use o servidor MCP para que os agentes busquem sozinhos (`search_episodes`, `get_episode`, `open_turn`):

```json
{"mcpServers":{"menvane":{"command":"menvane","args":["mcp"]}}}
```

---

## Privacidade

- **Local por padrão.** O daemon, o banco, o socket e a UI web ficam na sua máquina; a UI escuta apenas em `127.0.0.1`.
- **Sem telemetria.** Nada é enviado a lugar nenhum, exceto aos endpoints de modelo que você configurar. Com um servidor de modelo local, nada sai da máquina.
- **Segredos são removidos** antes de qualquer gravação, e o `.menvaneignore` deixa caminhos escolhidos totalmente de fora.

Os detalhes estão em [Segurança e privacidade](docs/security-and-privacy.md) (em inglês). Para reportar uma vulnerabilidade, veja [SECURITY.md](SECURITY.md).

---

## Documentação

A documentação está em inglês.

- [Índice da documentação](docs/README.md)
- [Pipeline](docs/pipeline.md) e [recuperação e entrega](docs/retrieval-and-delivery.md)
- [Configuração](docs/configuration.md), [UI de configurações](docs/ui-settings.md) e [conectores](docs/connectors-guide.md)
- [Arquitetura](docs/architecture.md): como é construído, para quem contribui

## Contribuindo

Issues e pull requests são bem-vindos. As versões seguem o [Versionamento Semântico](https://semver.org/lang/pt-BR/) e estão listadas em [CHANGELOG.md](CHANGELOG.md). Use [Conventional Commits](https://www.conventionalcommits.org/) (veja [AGENTS.md](AGENTS.md)) e confira que `cargo fmt --check`, `cargo clippy` e `cargo test` passam.

## Licença

Distribuído sob a [licença MIT](LICENCE.md).
