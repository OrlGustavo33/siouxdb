# SiouxDB

**O banco de dados em arquivo para dados em que você precisa confiar.**

Banco relacional embutido, com SQL, num arquivo só, como o SQLite. A diferença está no miolo:

- **cifrado por padrão**, inclusive por coluna, com permissões garantidas pela criptografia;
- **verificável**, com cadeia de hashes que prova que ninguém alterou o passado;
- **histórico consultável**: toda mudança fica registrada (`AS OF`).

> **Estado: beta (v0.1.0).** Motor embutido completo para microserviços: SQL, transações com WAL, cifra, livro-razão verificável, histórico (`AS OF`), backup a quente testado. Formato de arquivo congelado (versão 1) e testado com quedas de energia simuladas. **Use para dados que você aceita perder ou que tenham outra fonte**, sempre com backup automático. Como usar num serviço: [`docs/GUIA_MICROSERVICO.md`](docs/GUIA_MICROSERVICO.md). Modo servidor ainda não existe.

*[English summary below.](#english-summary)*

---

## A ideia

Bancos embutidos comuns **sobrescrevem** o dado: o `UPDATE` apaga o valor antigo, o arquivo fica aberto para quem o copiar e ninguém consegue provar que um registro antigo não foi mexido. O SiouxDB funciona como um **livro-razão**:

- toda mudança é anexada, com hora, e nada é apagado no lugar;
- cada bloco gravado leva o hash do anterior; pontos de controle são assinados e podem ser ancorados num carimbo de tempo externo;
- o arquivo inteiro é cifrado, e cada coluna sensível tem a própria chave. Quem não recebeu a chave de uma coluna **não consegue lê-la, nem com outro programa**;
- destruir a chave de uma pessoa deixa os dados dela ilegíveis, inclusive no histórico e nos backups (direito de exclusão da LGPD/GDPR).

```sql
CREATE TABLE clientes (
  nome     TEXTO,
  cpf      TEXTO CRIPTOGRAFADO PESQUISAVEL,
  titular  CHAVE_TITULAR
);

SELECT * FROM estoque AS OF '2026-11-20 10:00';  -- como estava ontem às 10h
VERIFY;                                          -- alguém alterou o passado?
SELECT SUM(total) FROM vendas WITH ERRO 1%;      -- resposta na hora, com margem de erro
```
*(sintaxe planejada; ainda não implementada)*

Para quem: saúde, jurídico, financeiro, governo, logs de auditoria, cofres de senhas e qualquer app que guarde dado pessoal num arquivo local.

## O ecossistema planejado

| Peça | O que faz |
|---|---|
| **siouxdb** (motor) | SQL relacional, transações, cifra nativa, histórico e verificação. Biblioteca Rust com interface C |
| **sioux-servidor** | O mesmo motor em **modo servidor**, como o PostgreSQL: fala o protocolo do PostgreSQL (psql, DBeaver, JDBC, sqlx... conectam direto), TLS 1.3, SCRAM e gerência de conexões com limites, fila e tempos configuráveis |
| **sioux-studio** | Cliente visual estilo DBeaver, em Tauri, com **painel de monitoramento em tempo real** (conexões, consultas/s, latência, cache, WAL, fila do escritor, saúde). Abre SiouxDB, PostgreSQL, MySQL, Firebird e SQLite |
| **sioux-backup** | Backup a quente, incremental e contínuo, verificado por hash e testado sozinho |
| **sioux-cluster** | Replicação opcional com Raft e quórum configurável |
| **sioux-ia** | IA local opcional: perguntas em português viram SQL conferido, busca por significado |
| **sioux** (CLI) e bibliotecas | Linha de comando, Python, Node e WebAssembly |
| **sioux-migra** | Migração de outros sistemas com mapeamento proposto por IA e revisado por pessoa, com certificado |
| **sioux-sync** | Sincronização contínua com PostgreSQL, MySQL e Firebird |
| **sioux-ponte** | Troca de sistema por partes, com o sistema antigo exposto como API segura |

Só o motor é obrigatório; o resto é opcional. Embutido (como o SQLite) ou servidor (como o PostgreSQL) é escolha de uso: o arquivo é o mesmo.

## Stack

- **Linguagem:** Rust (edição 2024), workspace Cargo, `unsafe` proibido por padrão.
- **SQL:** `sqlparser` + dialeto próprio; execução vetorizada.
- **Armazenamento:** páginas próprias (sem `mmap`), WAL com gravação em grupo, camada quente em log, camada fria em colunas comprimidas com resumos por bloco.
- **Criptografia:** só bibliotecas auditadas (RustCrypto): XChaCha20-Poly1305 / AES-256-GCM, Argon2id, BLAKE3, Ed25519, HMAC para índice cego.
- **Integridade:** cadeia de hashes, Merkle Mountain Range, pontos de controle assinados.
- **Interfaces:** C (`cbindgen`), Python (`pyo3`), Node (`napi-rs`), WebAssembly; Studio em Tauri.
- **Cluster:** Raft (`openraft`).
- **Qualidade:** simulação determinística com quedas de energia, fuzzing (`cargo-fuzz`), comparação de resultados com o SQLite (`sqllogictest`), Miri, `cargo-deny`, benchmarks contra SQLite e DuckDB.

## Estado e roteiro

| Versão | Conteúdo |
|---|---|
| **v0.1** | Núcleo confiável: arquivo cifrado, SQL básico, transações, WAL, cadeia de hashes, `VERIFY`, `AS OF`, CLI e interface C |
| v0.2 | Modo servidor (protocolo do PostgreSQL, gerência de conexões), Studio com painel em tempo real e Backup |
| v0.3 | Migra, Sync e Ponte |
| v0.4 | Análise e desempenho: colunas, índices adaptativo e aprendido, perfis e ajuste automático |
| v0.5+ | Cluster com Raft e IA local |

**Feito até agora (M0 a M4):**
- workspace e CI em Linux, macOS e Windows;
- `siouxdb-vfs`: disco real e disco simulado. O simulado reproduz queda de energia com gravações perdidas ou cortadas no meio de um setor, de forma determinística por semente;
- `siouxdb-armazenamento`: páginas com verificação (CRC32C + número da página), cabeçalho em duas cópias alternadas, cache SIEVE e paginador. Testado com centenas de quedas simuladas: nunca aceita página misturada;
- `siouxdb-cripto`: arquivo **cifrado por padrão** — cada página com XChaCha20-Poly1305 (página trocada de lugar ou alterada não decifra), senha por Argon2id, chave do arquivo em envelope (trocar a senha não recifra nada) e cabeçalho autenticado. Os testes de queda de energia rodam também com cifra;
- `siouxdb-transacoes`: **WAL** com CRC encadeado, transações **tudo ou nada**, um escritor por vez em **fila justa**, **confirmação em grupo**, leitores com **foto** que nunca esperam, checkpoint automático e **trava de arquivo**. Sincronia configurável (`Total`: nada confirmado se perde; `Normal`: mais rápido). Testado com um modelo que roda transações e quedas de energia aleatórias nos quatro modos (claro/cifrado × Total/Normal);
- `siouxdb-indices`: **árvore B+** em páginas (chaves de tamanho variável, separadora curta, cursor por faixa, verificador de estrutura), testada contra o `BTreeMap` do Rust com milhares de operações aleatórias;
- `siouxdb-catalogo`: **tabelas versionadas** — a camada quente é um livro-razão onde toda gravação anexa uma versão; índice da chave primária; histórico por linha e leitura **como estava no LSN tal**; catálogo com `sys_tabelas` e `sys_colunas`;
- **valores grandes** (linha de até 16 MiB, em páginas de transbordo), **compactação** do histórico e **backup a quente**;
- **tipos `DECIMAL`** (exato, 10 casas: `0.1 + 0.2 = 0.3`) e **`DATAHORA`** (ISO, UTC), **`DEFAULT`**, **numeração automática** (`SERIAL`) e **`ALTER TABLE`** (`ADD COLUMN` sem regravar nada, `RENAME`);
- **manutenção automática** (`siouxdb::manutencao`): compacta tabelas com muito histórico e faz **backup periódico** com rodízio e teste de restauração (abre e lê a cópia inteira); **cache automático** (1/8 da memória, 16–512 MiB);
- **formato 1 congelado**: arquivos de exemplo em `spec/exemplos/` são abertos em todo CI; testes de robustez (arquivo e WAL estragados, SQL aleatório) e simulação noturna longa (`.github/workflows/noturno.yml`);
- **índices secundários** (inclusive `UNIQUE`) e **SQL** (`siouxdb-sql`): `CREATE/DROP TABLE|INDEX`, `INSERT` com conflito e **upsert** (`ON CONFLICT DO UPDATE SET … excluded.col`), **`RETURNING`** em `INSERT`/`UPDATE`/`DELETE`, `SELECT` com `DISTINCT`/`WHERE`/`GROUP BY`/`HAVING`/`ORDER BY`/`LIMIT`/`AS OF`, **`UNION [ALL]`**, **subconsultas** (`IN (SELECT …)`, `EXISTS`, escalar), `CASE`, `CAST`, `COUNT(DISTINCT …)`, `UPDATE`, `DELETE`, `EXPLAIN`, parâmetros `?`/`$1`;
- **comparado com o SQLite**: milhares de consultas aleatórias rodam nos dois bancos a cada mudança e têm de dar o mesmo resultado; as diferenças propositais (o SiouxDB é mais rígido com tipos e divisão por zero) estão em `docs/DIFERENCAS_SQLITE.md`. Funções: `ABS`, `COALESCE`, `IFNULL`, `NULLIF`, `LENGTH`, `UPPER`, `LOWER`, `SUBSTR`, `TRIM`, `REPLACE`, `INSTR`, `ROUND`, `||`;
- **memória limitada**: transação grande derrama páginas no WAL antes de confirmar (64 MiB na memória, ajustável); SELECT, JOIN, GROUP BY, UPDATE e DELETE andam em fluxo, e o que uma consulta precisa guardar tem limite (512 MiB, ajustável): passou, erro claro em vez de o processo morrer. Teste no CI: 60 MiB de dados com pico de 16 MiB;
- **livro-razão**: cada confirmação entra numa cadeia de hashes (BLAKE3) que fixa o estado inteiro do banco (soma LtHash de todas as páginas). `VERIFY` pega página alterada, página que voltou a uma versão antiga (mesmo cifrada) e entrada do histórico mexida; com uma **âncora** guardada fora (`sioux ancora`), pega também um arquivo que voltou inteiro no tempo;
- comando `sioux criar | info | verificar [--ancora] | ancora | trocar-senha | checkpoint | tabelas | sql | backup | compactar`.
- `siouxdb-metricas`: histograma sem trava, séries de 60 s e alertas configuráveis;
- **SiouxDB Studio** (`studio/`, Tauri): painel de monitoramento em tempo real sobre um arquivo ou uma demonstração com carga gerada.

### Primeiros números

Banco **cifrado**, páginas de 8 KiB, cada transação altera 1 página, 2 leitores lendo o tempo todo. Intel i5-7500T (4 núcleos), SSD SATA, ext4, Linux. Medido com `cargo run --release -p siouxdb-transacoes --example carga -- <escritores> 4 <total|normal>`:

| Sincronia | Escritores | Confirmações/s | Confirmações por `fsync` | Latência p50 / p99 |
|---|---|---|---|---|
| Total | 1 | 360 | 1,0 | 2,9 / 6,3 ms |
| Total | 8 | 1.348 | 4,1 | 5,8 / 12,6 ms |
| Total | 32 | 4.115 | 15,1 | 7,3 / 23,1 ms |
| Normal | 1 | 7.788 | 205 | 0,07 / 0,18 ms |
| Normal | 8 | 6.291 | 208 | 0,85 / 9,4 ms |

Números de antes do **livro-razão**. Com ele, cada confirmação também reescreve a cabeça do razão e faz o hash das páginas alteradas (a versão velha sai de um cache pelo LSN; ~10 µs por página nova de 8 KiB nesta máquina). Na sincronia Total nada muda, porque o limite continua sendo o `fsync`. Na Normal, o pior caso (1 página por transação) cai para **4,0 mil/s** com 1 escritor e **3,3 mil/s** com 8. Um `INSERT` SQL de uma linha por transação vai de 2,2 mil/s para 1,6 mil/s.

**Contra o SQLite** (mesma máquina e disco, 200 mil pedidos, cache de 64 MiB, SQLite 3.46 em modo WAL com comandos preparados). `cargo run --release -p siouxdb-sql --example contra_sqlite`. Primeira medição, 1ª rodada de otimização (CRC por instrução da CPU, SQL analisado guardado, catálogo lido uma vez, top-k com descarte cedo, páginas lembradas, índice cobridor) e 2ª rodada (só as colunas usadas são lidas, `fsync` do modo normal só no checkpoint, WAL reaproveitado, hash do livro-razão guardado por página):

| Operação | SQLite | SiouxDB (sem cifra) | SiouxDB ÷ SQLite (início → 1ª → 2ª) |
|---|---|---|---|
| INSERT, 1 por transação, durabilidade total (fsync) | 389/s | 358/s | 0,69× → 1,04× → **0,92×** (o disco oscila ±10%) |
| INSERT, 1 por transação, durabilidade normal | 17–36 mil/s | **6,7 mil/s** | 0,09× → 0,07× → **0,19×** |
| INSERT em lote | 0,7–0,9 mi linhas/s | 270 mil linhas/s | 0,16× → 0,39× → 0,30× |
| SELECT pela chave | 336 mil/s | 183–200 mil/s | 0,37× → 0,60× → 0,54–0,60× |
| SELECT por índice (COUNT de um cliente, ~100 linhas) | 156 mil/s | 34 mil/s | 0,03× → 0,22× → 0,22× |
| GROUP BY na tabela inteira | 3,4 mi linhas/s | 2,5–2,7 mi linhas/s | 0,47× → 0,74× → **0,78×** |
| ORDER BY ... LIMIT 10 | 13 mi linhas/s | 4,1 mi linhas/s | 0,09× → 0,28× → **0,31×** |
| JOIN + GROUP BY | 2,6 mi linhas/s | 0,77 mi linhas/s | 0,17× → 0,29× → **0,30×** |
| UPDATE de 10% | 186 mil linhas/s | 101 mil linhas/s | 0,30× → 0,42× → **0,55×** |

A cifra custa pouco (0–15%). **3ª rodada (trechos no WAL):** cada INSERT gravava ~4 páginas inteiras de 8 KiB no WAL (33 KB); agora grava só os bytes que mudaram (**4,8 KB**, 7× menos), o que alivia o `fsync` do checkpoint. Banco cifrado ainda grava páginas inteiras. O que pesa agora é CPU (~90 µs por INSERT antes de qualquer `fsync`; o SQLite inteiro leva ~50 µs), e o maior pedaço é o hash do livro-razão (~9 µs por página alterada).

Tabela com 1 milhão de linhas (3 colunas, inseridas em ordem embaralhada, lotes de 10 mil por transação), `cargo run --release -p siouxdb-catalogo --example linhas -- 1000000 <pasta> <cache>`:

| Cache | Inserir | Buscar pela chave (frio / quente) | Varrer |
|---|---|---|---|
| 1.024 páginas (8 MiB, padrão) | 24,8 mil/s | 13,8 mil/s / 14,1 mil/s | 28,8 mil linhas/s |
| 20.000 páginas (160 MiB) | 25,1 mil/s | 200 mil/s / 431 mil/s | 1,38 milhão linhas/s |

Arquivo de 116 MiB, índice com 3 níveis. Com cache menor que o banco, cada página que sai do cache precisa ser lida e decifrada de novo; o cache padrão vai ganhar ajuste automático no M8.

Na sincronia Total o limite é o `fsync` do disco; a confirmação em grupo é o que faz o número subir com mais escritores. Ainda não há comparação com SQLite (fica para o M8, com o mesmo roteiro de carga).

## Usar hoje (embutido)

```sql
CREATE TABLE clientes (id SERIAL PRIMARY KEY, nome TEXTO NOT NULL, cidade TEXTO, saldo DECIMAL DEFAULT 0, criado DATAHORA DEFAULT AGORA());
ALTER TABLE clientes ADD COLUMN apelido TEXTO;
CREATE INDEX clientes_cidade ON clientes (cidade);
INSERT INTO clientes (nome, cidade, saldo) VALUES ('ANA', 'SP', 10.5), ('BIA', 'RJ', 0.1);
SELECT cidade, COUNT(*), SUM(saldo) FROM clientes WHERE saldo >= ? GROUP BY cidade ORDER BY 2 DESC LIMIT 10;
UPDATE clientes SET saldo = saldo + 1 WHERE cidade = 'SP';
SELECT * FROM clientes AS OF 3 WHERE id = 1;   -- como estava na confirmação 3
EXPLAIN SELECT * FROM clientes WHERE cidade = 'SP';   -- "índice clientes_cidade"
SELECT * FROM sys_tabelas;   -- e sys_colunas, sys_indices
```

- Em Rust: `siouxdb::abrir_ou_criar` + `siouxdb::sql::executar` (dentro de uma transação) / `siouxdb::sql::consultar` (numa leitura).
- Pela linha de comando: `sioux sql banco.sdb "SELECT ..."`.
- Por HTTP: o exemplo [`exemplos/microservico`](exemplos/microservico) (`POST /sql` e rotas REST), com token obrigatório.

```sql
SELECT c.nome, SUM(p.total) FROM clientes c LEFT JOIN pedidos p ON p.cliente_id = c.id GROUP BY c.nome;
```

O SQL é um subconjunto: `INNER JOIN` e `LEFT JOIN` (com apelidos, vários seguidos, busca pela chave ou índice na tabela da direita); subconsulta só independente (a que usa coluna da consulta de fora dá erro claro: use JOIN); ainda sem `RIGHT`/`FULL JOIN`, funções de janela, `CHECK` e chave estrangeira; transação só dentro de uma chamada (vários comandos separados por `;` valem juntos). O planejador usa a chave primária ou um índice quando o `WHERE` tem `coluna = valor` ou faixas; um teste diferencial compara 1.500 consultas aleatórias com o mesmo filtro calculado fora do banco.

## Compilar e testar

```bash
git clone https://github.com/OrlGustavo33/siouxdb
cd siouxdb
cargo test
cargo run -p siouxdb-cli -- criar teste.sdb     # pede uma senha (cifrado por padrão)
cargo run -p siouxdb-cli -- info teste.sdb
```

## Como o projeto nasceu

O SiouxDB foi **idealizado pela Sioux** (SiouxSys, sistemas de gestão para varejo, atacado e serviços) a partir da necessidade de guardar dados de clientes com segurança, migrar bases de sistemas antigos e provar a integridade de registros financeiros e fiscais.

O desenho e o código estão sendo desenvolvidos com o **Claude**, da Anthropic, usando o **Claude Code dentro do VS Code**: arquitetura, código, testes e documentação escritos em parceria com a IA, com revisão e decisão humanas. Contribuições de pessoas são muito bem-vindas.

## Contribuir e segurança

- Como contribuir: [`CONTRIBUTING.md`](CONTRIBUTING.md).
- Falhas de segurança: **não abra issue pública**, siga [`SECURITY.md`](SECURITY.md).
- Especificações: [`spec/`](spec/).

## Licença

Escolha a que preferir: [MIT](LICENSE-MIT) ou [Apache-2.0](LICENSE-APACHE).

Toda contribuição enviada para este projeto é licenciada nos mesmos dois termos, salvo aviso explícito em contrário.

---

## English summary

**SiouxDB** is an embedded relational SQL database in a single file, written in Rust, designed for data you need to trust:

- **encrypted by default**, including per-column keys, where permissions are enforced cryptographically;
- **tamper-evident**, with a hash chain, Merkle Mountain Range and signed checkpoints;
- **time travel**: every change is kept and queryable with `AS OF`.

It can also run in **server mode**, like PostgreSQL: same file, speaking the PostgreSQL wire protocol (so `psql`, JDBC, `sqlx`, etc. connect as-is), TLS 1.3 + SCRAM, and careful connection management (per-user/IP limits, admission queue, idle-in-transaction timeouts, fair single-writer queue, graceful shutdown).

The planned ecosystem adds a desktop studio (Tauri) with a simple real-time monitoring dashboard, hot/incremental backups, optional Raft replication, optional local AI, and migration, sync and bridge tools for moving off legacy databases.

**Status: pre-alpha.** The disk layer (with a deterministic crash simulator) and checksummed page storage (dual header, SIEVE cache) and per-page encryption (XChaCha20-Poly1305, Argon2id password, envelope key, authenticated header) exist today. Do not store real data yet.

The project was conceived by **Sioux** (SiouxSys) and is being built with **Claude** (Anthropic) through **Claude Code in VS Code**, with human review. It is dual-licensed under MIT or Apache-2.0.
