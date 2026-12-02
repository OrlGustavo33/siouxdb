# SiouxDB num microserviço

Guia para colocar o SiouxDB **embutido** num serviço Rust: cada serviço tem o seu arquivo,
aberto por um processo só, como o SQLite. Não existe servidor de banco separado (o modo
servidor vem depois).

> **Estado: beta (v0.1).** Use para dados que você aceita perder ou que tenham outra fonte.
> O formato do arquivo está congelado (versão 1) e testado com quedas de energia simuladas,
> mas o projeto é novo: mantenha backup automático (seção 6) desde o primeiro dia.

Exemplo que compila no CI e mostra tudo abaixo: [`crates/siouxdb/examples/servico_minimo.rs`](../crates/siouxdb/examples/servico_minimo.rs).
Serviço HTTP completo (axum, token, backup por rota, SIGTERM): [`exemplos/microservico`](../exemplos/microservico).

## 1. Dependência

```toml
[dependencies]
siouxdb = { git = "https://github.com/OrlGustavo33/siouxdb", tag = "v0.1.0" }
```

Rust 1.85 ou mais novo. Sem dependência de C.

## 2. Abrir uma vez e compartilhar

```rust
use std::sync::Arc;
use siouxdb::transacoes::{Config, Sincronia};

let banco = Arc::new(siouxdb::abrir_ou_criar(
    "/var/lib/meu-servico/dados.sdb".as_ref(),
    Some(senha.as_bytes()),          // None = arquivo em claro
    Config { sincronia: Sincronia::Total, ..Config::default() },
)?);
```

- **Um processo por arquivo.** O segundo que tentar abrir recebe "em uso". Não rode duas
  réplicas do serviço apontando para o mesmo arquivo nem para um disco de rede.
- O banco é `Send + Sync`: guarde num `Arc` no estado do serviço.
- **Sincronia:** `Total` = toda confirmação vai ao disco antes de responder (nada confirmado
  se perde; ~300–450 confirmações/s num SSD comum, mais com várias threads graças à
  confirmação em grupo). `Normal` = o `fsync` fica para o checkpoint, como o SQLite em
  WAL + `NORMAL` (milhares/s); numa queda de **energia** podem sumir as confirmações
  desde o último checkpoint, nunca metade de uma. Queda só do processo não perde nada.
- O WAL fica ao lado (`dados.sdb-wal`). Os dois arquivos andam juntos.

## 3. Esquema: idempotente, na subida

```rust
let mut tx = banco.escrever()?;
siouxdb::sql::executar(&mut tx,
    "CREATE TABLE IF NOT EXISTS pedidos (
         id SERIAL PRIMARY KEY, cliente TEXT NOT NULL, total DECIMAL NOT NULL,
         criado DATAHORA DEFAULT CURRENT_TIMESTAMP);
     CREATE INDEX IF NOT EXISTS pedidos_cliente ON pedidos (cliente)", &[])?;
tx.confirmar()?;
```

Migrações: `ALTER TABLE t ADD COLUMN c TIPO [DEFAULT ...]`, `ALTER TABLE t RENAME [COLUMN] ...`,
`CREATE/DROP INDEX`. Linhas antigas ganham o `DEFAULT` da coluna nova sem regravar a tabela.
Guarde a versão do esquema numa tabela sua (`CREATE TABLE IF NOT EXISTS esquema (versao INTEGER)`).

## 4. Gravar e ler

```rust
use siouxdb::catalogo::Valor;

// Escrita: uma transação por vez (fila justa); vários comandos separados por `;` valem juntos.
let mut tx = banco.escrever()?;
let r = siouxdb::sql::executar(&mut tx,
    "INSERT INTO pedidos (cliente, total) VALUES (?, ?) RETURNING id",
    &[Valor::Texto(cliente), Valor::Texto("19.90".into())])?;   // texto vira DECIMAL exato
tx.confirmar()?;                      // sem confirmar (ou com erro no meio): nada vale
let id = &r[0].linhas[0][0];

// Leitura: uma foto do banco; nunca espera o escritor.
let foto = banco.ler()?;
let s = siouxdb::sql::consultar(&foto, "SELECT * FROM pedidos WHERE cliente = ?", &[Valor::Texto(cliente)])?;
```

**Com tokio/axum**, as chamadas ao banco bloqueiam (disco e `fsync`): rode dentro de
`tokio::task::spawn_blocking(move || { ... })`, como faz `exemplos/microservico` (função `no_banco`).

Leitura antiga: `SELECT ... FROM t AS OF <lsn>` (histórico até a última compactação).

## 5. SQL que existe (v0.1)

- `CREATE/ALTER/DROP TABLE`, `CREATE [UNIQUE] INDEX`, tipos `INTEGER`, `SERIAL`, `DECIMAL`
  (exato, 10 casas: use para dinheiro), `REAL`, `TEXT`, `BYTES`, `BOOLEAN`, `DATAHORA`;
- `INSERT` com `OR IGNORE`/`OR REPLACE`, **upsert** `ON CONFLICT (id) DO UPDATE SET c = excluded.c [WHERE ...]`
  (conflito na chave primária) e **`RETURNING`** em `INSERT`, `UPDATE` e `DELETE`;
- `SELECT` com `DISTINCT`, `INNER/LEFT JOIN`, `WHERE`, `GROUP BY`, `HAVING`, `ORDER BY`,
  `LIMIT/OFFSET`, `UNION [ALL]`, subconsultas independentes (`IN (SELECT ...)`, `EXISTS`, escalar),
  `CASE`, `CAST`, `COUNT/SUM/AVG/MIN/MAX` (com `DISTINCT`), `LIKE`, `BETWEEN`, `COALESCE`,
  `SUBSTR`, `TRIM`, `REPLACE`, `ROUND`, `NOW()`...;
- parâmetros `?` ou `$1`. **Sempre use parâmetros** para valores vindos de fora.

**Ainda não existe:** subconsulta correlacionada (use JOIN), `RIGHT/FULL JOIN`, funções de
janela, `CHECK`, chave estrangeira (confira no código do serviço), gatilhos, visões, transação
interativa por SQL (`BEGIN`/`COMMIT`: use `escrever()`/`confirmar()`).

**Mais rígido que o SQLite** (de propósito): divisão por zero, texto em coluna numérica,
comparação de tipos diferentes e `CAST('abc' AS INTEGER)` dão erro em vez de um valor
inventado. Lista completa: [`DIFERENCAS_SQLITE.md`](DIFERENCAS_SQLITE.md).

**Memória:** cada consulta tem limite de 512 MiB (`sql::definir_limite_memoria`); passou,
dá `MemoriaEsgotada` em vez de derrubar o serviço. Transações grandes vão para o WAL antes
de confirmar e não enchem a memória.

## 6. Backup e restauração

```rust
use siouxdb::manutencao::{ConfigBackup, ConfigManutencao};
let _manutencao = siouxdb::manutencao::iniciar(Arc::clone(&banco), ConfigManutencao {
    backup: Some(ConfigBackup {
        senha_para_testar: Some(senha.clone().into_bytes()), // cada cópia é aberta e lida inteira
        ..ConfigBackup::em("/mnt/outro-disco/backups/meu-servico") // 1 por dia, guarda 7
    }),
    ..Default::default()
});   // para quando `_manutencao` sai de escopo
```

- A cópia é **a quente** (o serviço continua) e consistente na última confirmação.
- Também compacta o histórico das tabelas com muitas versões por linha.
- Leve as cópias para fora da máquina (rclone, S3...).

**Restaurar:** pare o serviço → copie o `.sdb` da cópia (e o `-wal`, se existir) para o
lugar do arquivo → `sioux verificar dados.sdb` → suba o serviço. Teste isso uma vez antes de
precisar.

## 7. Integridade e acompanhamento

- `banco.verificar_razao(Some(&ancora))` confere todas as páginas contra o livro-razão e a
  cadeia de hashes. Guarde a **âncora** (`banco.ancora()`, texto `lsn:hash`) fora do banco
  (log, outro serviço): com ela dá para provar que o arquivo não foi alterado nem voltou no
  tempo. Pela linha de comando: `sioux verificar dados.sdb --ancora lsn:hash`.
- Por SQL: `VERIFY` ou `VERIFY 'lsn:hash'`.
- `banco.estatisticas()`: confirmações, LSNs escrito/durável/checkpoint, cache, WAL, latência.

## 8. Ao parar o serviço

Trate SIGTERM: pare de aceitar requisições, espere as que estão no meio e chame
`banco.checkpoint()`. Não é obrigatório (o WAL é refeito na próxima abertura), mas a subida
fica mais rápida.

## 9. Lista para ligar em produção

- [ ] Arquivo em disco local (não NFS/SMB), um processo por arquivo.
- [ ] Senha do banco num cofre/variável de ambiente (sem senha o arquivo fica em claro).
- [ ] `Sincronia::Total` se cada confirmação importa; `Normal` se aceitar perder segundos numa queda de energia.
- [ ] Manutenção com backup testado, cópias em outro disco/fora da máquina.
- [ ] Restauração ensaiada uma vez.
- [ ] Âncora guardada fora do banco e `verificar_razao` agendado (ex.: diário).
- [ ] Chamadas ao banco em `spawn_blocking` (tokio).
- [ ] Checkpoint no SIGTERM.
