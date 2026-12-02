# Mudanças

## 0.1.0 — 2026-12-02

Primeira versão para uso em microserviços (beta: dados que você aceita perder, com backup).
Guia: [`docs/GUIA_MICROSERVICO.md`](docs/GUIA_MICROSERVICO.md).

- **Motor:** arquivo único cifrado (XChaCha20-Poly1305, senha com Argon2id) ou em claro;
  WAL com CRC encadeado, confirmação em grupo, escritor único em fila justa, leitores com
  foto; checkpoint automático; transação grande derrama no WAL (memória limitada).
- **WAL v2:** quadros de trecho — cada confirmação grava só os bytes que mudaram (INSERT:
  33 KB → 4,8 KB). WAL v1 continua sendo lido.
- **Livro-razão:** soma LtHash de todas as páginas + cadeia de hashes por confirmação;
  `VERIFY`, âncora `lsn:hash`, pega página alterada ou arquivo que voltou no tempo. Soma v2
  (mais barata); banco v1 passa para v2 sozinho na primeira confirmação.
- **SQL:** tabelas, índices (inclusive únicos e cobridores), INSERT com upsert
  (`ON CONFLICT DO UPDATE SET ... excluded.col`) e `RETURNING`, SELECT com JOIN, GROUP BY,
  HAVING, DISTINCT, UNION [ALL], subconsultas independentes, CASE, CAST,
  COUNT/SUM/AVG(DISTINCT), `AS OF`; UPDATE/DELETE com `RETURNING`; consultas em fluxo com
  limite de memória.
- **Manutenção:** compactação do histórico e backup a quente com rodízio e teste da cópia.
- **Qualidade:** simulação com quedas de energia, 30 mil consultas comparadas com o SQLite,
  formato 1 congelado com arquivos de exemplo abertos em todo CI.
- **Ainda não:** modo servidor, subconsulta correlacionada, RIGHT/FULL JOIN, funções de
  janela, CHECK, chave estrangeira, BEGIN/COMMIT por SQL.
