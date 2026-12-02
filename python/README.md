# SiouxDB no Python

Módulo `siouxdb` feito com PyO3. Ele usa o mesmo motor do Rust: o arquivo é cifrado, guarda o livro-razão e aceita `AS OF`.

```bash
pip install maturin
maturin develop --release        # dentro de um venv; ou: maturin build --release
```

```python
import siouxdb
from decimal import Decimal

with siouxdb.Banco("dados.sdb", senha=b"segredo", sincronia="normal") as bd:
    bd.executar("CREATE TABLE IF NOT EXISTS t (id SERIAL PRIMARY KEY, nome TEXT, saldo DECIMAL)")
    bd.executar_muitos("INSERT INTO t (nome, saldo) VALUES (?, ?)", [["ana", Decimal("10.50")], ["bia", 3]])
    bd.lote([("UPDATE t SET saldo = saldo + ? WHERE nome = ?", [1, "ana"]),
             ("DELETE FROM t WHERE nome = ?", ["bia"])])            # tudo ou nada
    colunas, linhas = bd.consultar("SELECT nome, saldo FROM t")     # foto; nunca grava
    print(bd.ancora(), bd.verificar())
```

- **Transações:** `executar`, `executar_muitos` e `lote` são, cada um, **uma transação**. Se algo falhar no meio, nada vale.
- **Leitura:** `consultar` lê numa foto do banco. Não espera quem está escrevendo e recusa qualquer comando que grave.
- **Tipos:**

  | Python | SiouxDB |
  |---|---|
  | `None` | `NULL` |
  | `bool` | `BOOLEAN` |
  | `int` | `INTEGER` |
  | `float` | `REAL` |
  | `str` | `TEXT` |
  | `bytes` | `BYTES` |
  | `decimal.Decimal` | `DECIMAL` (até 10 casas) |
  | `datetime`/`date` | texto ISO |

  `DATAHORA` volta como texto ISO.
- **Erros:** chegam como `siouxdb.Erro`.
- **GIL:** é liberado durante o trabalho no banco, então dá para usar o mesmo `Banco` em várias threads.
- **Arquivo:** um processo por arquivo; um segundo processo recebe o erro "em uso".

Fica fora do workspace porque as macros do PyO3 geram `unsafe` e o motor proíbe `unsafe`.
