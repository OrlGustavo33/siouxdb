//! Ligação do SiouxDB com Python.
//!
//! ```python
//! import siouxdb
//! bd = siouxdb.Banco("dados.sdb", senha=b"segredo")          # abre ou cria
//! bd.executar("CREATE TABLE IF NOT EXISTS t (id SERIAL PRIMARY KEY, nome TEXT)")
//! bd.executar_muitos("INSERT INTO t (nome) VALUES (?)", [["ana"], ["bia"]])   # uma transação
//! bd.lote([("DELETE FROM t WHERE id = ?", [1]), ("UPDATE t SET nome = ? WHERE id = ?", ["x", 2])])
//! colunas, linhas = bd.consultar("SELECT * FROM t WHERE nome = ?", ["x"])   # foto, nunca espera escritor
//! ```
//!
//! Cada chamada de escrita é UMA transação: confirma no fim ou desfaz tudo se algo falhar.
//! O GIL é solto durante o trabalho no banco (outras threads Python continuam).

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use pyo3::create_exception;
use pyo3::exceptions::PyException;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyBytes, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};
use sdb::BancoArquivo;
use sdb::catalogo::{Decimal, Valor};
use sdb::transacoes::{Config, Sincronia};

create_exception!(
    siouxdb,
    Erro,
    PyException,
    "Erro do SiouxDB (SQL, disco, senha, arquivo em uso...)."
);

fn erro(e: impl std::fmt::Display) -> PyErr {
    Erro::new_err(e.to_string())
}

// ---------- conversão de valores ----------

fn para_valor(v: &Bound<'_, PyAny>) -> PyResult<Valor> {
    if v.is_none() {
        return Ok(Valor::Nulo);
    }
    if v.is_instance_of::<PyBool>() {
        return Ok(Valor::Booleano(v.extract()?));
    }
    if v.is_instance_of::<PyInt>() {
        return Ok(Valor::Inteiro(v.extract()?));
    }
    if v.is_instance_of::<PyFloat>() {
        return Ok(Valor::Real(v.extract()?));
    }
    if v.is_instance_of::<PyString>() {
        return Ok(Valor::Texto(v.extract()?));
    }
    if v.is_instance_of::<PyBytes>() {
        return Ok(Valor::Bytes(v.extract()?));
    }
    let tipo = v.get_type().name()?.to_string();
    match tipo.as_str() {
        "Decimal" => {
            let s: String = v.str()?.extract()?;
            Decimal::de_texto(&s).map(Valor::Decimal).ok_or_else(|| {
                erro(format!(
                    "Decimal fora do alcance do SiouxDB (10 casas): {s}"
                ))
            })
        }
        // Datas viram texto ISO; o SQL converte para DATAHORA quando a coluna for desse tipo.
        "datetime" | "date" | "time" => Ok(Valor::Texto(v.call_method0("isoformat")?.extract()?)),
        _ => Err(erro(format!(
            "tipo Python sem equivalente no SiouxDB: {tipo}"
        ))),
    }
}

fn para_valores(params: Option<&Bound<'_, PyAny>>) -> PyResult<Vec<Valor>> {
    match params {
        None => Ok(Vec::new()),
        Some(p) if p.is_none() => Ok(Vec::new()),
        Some(p) => p.try_iter()?.map(|v| para_valor(&v?)).collect(),
    }
}

fn para_python<'py>(py: Python<'py>, v: &Valor) -> PyResult<Bound<'py, PyAny>> {
    Ok(match v {
        Valor::Nulo => py.None().into_bound(py),
        Valor::Inteiro(i) => i.into_pyobject(py)?.into_any(),
        Valor::Real(f) => f.into_pyobject(py)?.into_any(),
        Valor::Texto(s) => s.into_pyobject(py)?.into_any(),
        Valor::Bytes(b) => PyBytes::new(py, b).into_any(),
        Valor::Booleano(b) => PyBool::new(py, *b).to_owned().into_any(),
        Valor::Decimal(d) => py
            .import("decimal")?
            .getattr("Decimal")?
            .call1((d.to_string(),))?,
        Valor::DataHora(m) => sdb::catalogo::datahora::para_texto(*m)
            .into_pyobject(py)?
            .into_any(),
    })
}

fn linhas_python<'py>(py: Python<'py>, linhas: &[Vec<Valor>]) -> PyResult<Bound<'py, PyList>> {
    let lista = PyList::empty(py);
    for l in linhas {
        let itens = l
            .iter()
            .map(|v| para_python(py, v))
            .collect::<PyResult<Vec<_>>>()?;
        lista.append(PyTuple::new(py, itens)?)?;
    }
    Ok(lista)
}

// ---------- banco ----------

/// Banco SiouxDB aberto. Um processo por arquivo; dentro do processo, pode ser usado de várias threads.
#[pyclass(frozen, module = "siouxdb")]
struct Banco {
    inner: RwLock<Option<Arc<BancoArquivo>>>,
    caminho: PathBuf,
}

impl Banco {
    fn bd(&self) -> PyResult<Arc<BancoArquivo>> {
        self.inner
            .read()
            .map_err(|_| erro("trava envenenada"))?
            .clone()
            .ok_or_else(|| erro("banco fechado"))
    }
}

#[pymethods]
impl Banco {
    /// Abre o banco em `caminho`, ou cria se não existir (cifrado se `senha` vier).
    /// `sincronia`: "total" (cada confirmação vai ao disco) ou "normal" (fsync no checkpoint).
    #[new]
    #[pyo3(signature = (caminho, senha=None, sincronia="normal"))]
    fn novo(
        py: Python<'_>,
        caminho: PathBuf,
        senha: Option<Vec<u8>>,
        sincronia: &str,
    ) -> PyResult<Self> {
        let sincronia = match sincronia {
            "total" => Sincronia::Total,
            "normal" => Sincronia::Normal,
            outro => {
                return Err(erro(format!(
                    "sincronia {outro:?}: use \"total\" ou \"normal\""
                )));
            }
        };
        let config = Config {
            sincronia,
            ..Config::default()
        };
        let c = caminho.clone();
        let bd = py
            .detach(move || sdb::abrir_ou_criar(&c, senha.as_deref(), config))
            .map_err(erro)?;
        Ok(Banco {
            inner: RwLock::new(Some(Arc::new(bd))),
            caminho,
        })
    }

    #[getter]
    fn caminho(&self) -> PathBuf {
        self.caminho.clone()
    }

    /// Roda um ou mais comandos (separados por `;`) numa transação. Devolve uma lista de
    /// dicionários {colunas, linhas, afetadas, ultimo_id}, um por comando.
    #[pyo3(signature = (sql, params=None))]
    fn executar<'py>(
        &self,
        py: Python<'py>,
        sql: &str,
        params: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyList>> {
        let bd = self.bd()?;
        let ps = para_valores(params)?;
        let sql = sql.to_owned();
        let saidas = py
            .detach(move || -> Result<_, String> {
                let mut tx = bd.escrever().map_err(|e| e.to_string())?;
                let s = sdb::sql::executar(&mut tx, &sql, &ps).map_err(|e| e.to_string())?;
                tx.confirmar().map_err(|e| e.to_string())?;
                Ok(s)
            })
            .map_err(erro)?;
        let lista = PyList::empty(py);
        for s in &saidas {
            let d = PyDict::new(py);
            d.set_item("colunas", &s.colunas)?;
            d.set_item("linhas", linhas_python(py, &s.linhas)?)?;
            d.set_item("afetadas", s.afetadas)?;
            d.set_item("ultimo_id", s.ultimo_id)?;
            lista.append(d)?;
        }
        Ok(lista)
    }

    /// O mesmo comando para cada lista de parâmetros, tudo numa transação. Devolve o total afetado.
    fn executar_muitos(
        &self,
        py: Python<'_>,
        sql: &str,
        lista_params: &Bound<'_, PyAny>,
    ) -> PyResult<u64> {
        let bd = self.bd()?;
        let lotes = lista_params
            .try_iter()?
            .map(|p| para_valores(Some(&p?)))
            .collect::<PyResult<Vec<_>>>()?;
        let sql = sql.to_owned();
        py.detach(move || -> Result<u64, String> {
            let mut tx = bd.escrever().map_err(|e| e.to_string())?;
            let mut total = 0;
            for ps in &lotes {
                for s in sdb::sql::executar(&mut tx, &sql, ps).map_err(|e| e.to_string())? {
                    total += s.afetadas;
                }
            }
            tx.confirmar().map_err(|e| e.to_string())?;
            Ok(total)
        })
        .map_err(erro)
    }

    /// Lista de (sql, params) numa transação só: ou tudo vale, ou nada. Devolve as linhas afetadas de cada um.
    fn lote(&self, py: Python<'_>, comandos: &Bound<'_, PyAny>) -> PyResult<Vec<u64>> {
        let bd = self.bd()?;
        let mut itens = Vec::new();
        for c in comandos.try_iter()? {
            let c = c?;
            let sql: String = c.get_item(0)?.extract()?;
            let ps = para_valores(Some(&c.get_item(1)?))?;
            itens.push((sql, ps));
        }
        py.detach(move || -> Result<Vec<u64>, String> {
            let mut tx = bd.escrever().map_err(|e| e.to_string())?;
            let mut afetadas = Vec::with_capacity(itens.len());
            for (sql, ps) in &itens {
                let s =
                    sdb::sql::executar(&mut tx, sql, ps).map_err(|e| format!("{e} (em: {sql})"))?;
                afetadas.push(s.iter().map(|x| x.afetadas).sum());
            }
            tx.confirmar().map_err(|e| e.to_string())?;
            Ok(afetadas)
        })
        .map_err(erro)
    }

    /// Consulta numa foto do banco (só leitura: comando que grava dá erro). Devolve (colunas, linhas).
    #[pyo3(signature = (sql, params=None))]
    fn consultar<'py>(
        &self,
        py: Python<'py>,
        sql: &str,
        params: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<(Vec<String>, Bound<'py, PyList>)> {
        let bd = self.bd()?;
        let ps = para_valores(params)?;
        let sql = sql.to_owned();
        let s = py
            .detach(move || -> Result<_, String> {
                if !sdb::sql::somente_leitura(&sql).map_err(|e| e.to_string())? {
                    return Err("consultar só aceita leitura (SELECT)".into());
                }
                let foto = bd.ler().map_err(|e| e.to_string())?;
                sdb::sql::consultar(&foto, &sql, &ps).map_err(|e| e.to_string())
            })
            .map_err(erro)?;
        Ok((s.colunas.clone(), linhas_python(py, &s.linhas)?))
    }

    /// Copia o WAL para o arquivo principal.
    fn checkpoint(&self, py: Python<'_>) -> PyResult<()> {
        let bd = self.bd()?;
        py.detach(move || bd.checkpoint()).map_err(erro)
    }

    /// Âncora atual do livro-razão (`lsn:hash`) para guardar fora do banco.
    fn ancora(&self, py: Python<'_>) -> PyResult<Option<String>> {
        let bd = self.bd()?;
        py.detach(move || bd.ancora().map(|a| a.map(|a| a.to_string())))
            .map_err(erro)
    }

    /// Confere todas as páginas contra o livro-razão. Devolve a lista de problemas (vazia = íntegro).
    fn verificar(&self, py: Python<'_>) -> PyResult<Vec<String>> {
        let bd = self.bd()?;
        py.detach(move || {
            bd.verificar_razao(None)
                .map(|r| r.problemas.iter().map(|p| p.to_string()).collect())
        })
        .map_err(erro)
    }

    /// Fecha o banco (faz checkpoint). Usar depois dá erro "banco fechado".
    fn fechar(&self, py: Python<'_>) -> PyResult<()> {
        let bd = self
            .inner
            .write()
            .map_err(|_| erro("trava envenenada"))?
            .take();
        if let Some(bd) = bd {
            py.detach(move || bd.checkpoint()).map_err(erro)?;
        }
        Ok(())
    }

    fn __enter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __exit__(
        &self,
        py: Python<'_>,
        _t: Py<PyAny>,
        _v: Py<PyAny>,
        _tb: Py<PyAny>,
    ) -> PyResult<bool> {
        self.fechar(py)?;
        Ok(false)
    }
}

#[pymodule(name = "siouxdb")]
fn modulo(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<Banco>()?;
    m.add("Erro", m.py().get_type::<Erro>())?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    Ok(())
}
