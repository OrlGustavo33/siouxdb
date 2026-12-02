//! Dados do banco para o Studio: objetos (tabelas, colunas, índices), editor SQL, navegação
//! e edição de linhas. Tudo passa pelo SQL do motor (as mesmas regras de um programa), sem
//! nada de janela. Testável com `cargo test`.

use serde::{Deserialize, Serialize};
use siouxdb::catalogo::tabela::Padrao;
use siouxdb::catalogo::{Tipo, Valor, catalogo, datahora};
use siouxdb::transacoes::Banco;
use siouxdb::vfs::{Vfs, VfsReal};
use std::time::Instant;

type Bd = Banco<<VfsReal as Vfs>::Arquivo>;

/// Uma coluna de tabela, para a árvore e para o editor de linhas.
#[derive(Debug, Clone, Serialize)]
pub struct ColunaInfo {
    pub nome: String,
    /// Nome do tipo para o SQL (`INTEGER`, `DECIMAL`, ...).
    pub tipo: String,
    pub chave: bool,
    pub nao_nulo: bool,
    pub auto: bool,
    /// Valor padrão, em texto (`agora` para a data do momento).
    pub padrao: Option<String>,
}

/// Um índice secundário.
#[derive(Debug, Clone, Serialize)]
pub struct IndiceInfo {
    pub nome: String,
    pub colunas: Vec<String>,
    pub unico: bool,
}

/// Uma tabela com o que o Studio mostra dela.
#[derive(Debug, Clone, Serialize)]
pub struct TabelaInfo {
    pub nome: String,
    pub colunas: Vec<ColunaInfo>,
    pub indices: Vec<IndiceInfo>,
    /// `CREATE TABLE` equivalente (para copiar).
    pub ddl: String,
}

/// Resultado de um comando SQL, pronto para a grade.
#[derive(Debug, Clone, Serialize, Default)]
pub struct ResultadoSql {
    /// O comando (um pedaço do texto, para identificar a aba).
    pub comando: String,
    pub colunas: Vec<String>,
    /// Coluna numérica (alinha à direita)?
    pub numericas: Vec<bool>,
    /// Valores em texto; `None` = NULL.
    pub linhas: Vec<Vec<Option<String>>>,
    pub afetadas: u64,
    pub ultimo_id: Option<i64>,
    /// Havia mais linhas do que o limite mostrado.
    pub truncado: bool,
    pub ms: f64,
}

/// Página de uma tabela.
#[derive(Debug, Clone, Serialize)]
pub struct Pagina {
    pub resultado: ResultadoSql,
    /// Total de linhas que passam no filtro.
    pub total: u64,
    /// Posições (na grade) das colunas da chave primária: é por elas que a linha é editada.
    pub chave: Vec<usize>,
}

/// Pedido de página de tabela.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct PedidoPagina {
    pub tabela: String,
    /// Condição SQL (o que vem depois do WHERE), opcional.
    pub filtro: Option<String>,
    pub ordem: Option<String>,
    #[serde(default)]
    pub desc: bool,
    #[serde(default)]
    pub deslocamento: u64,
    pub limite: Option<u64>,
    /// Ver a tabela como estava depois desta confirmação (`AS OF`).
    pub como_estava: Option<u64>,
}

/// Linhas mostradas por resultado no editor SQL (o resto fica marcado como truncado).
pub const LINHAS_MAXIMAS: usize = 5_000;

/// Nome entre aspas duplas para o SQL.
fn citar(nome: &str) -> String {
    format!("\"{}\"", nome.replace('"', "\"\""))
}

fn nome_tipo(t: Tipo) -> &'static str {
    match t {
        Tipo::Inteiro => "INTEGER",
        Tipo::Real => "REAL",
        Tipo::Texto => "TEXT",
        Tipo::Bytes => "BYTES",
        Tipo::Booleano => "BOOLEAN",
        Tipo::Decimal => "DECIMAL",
        Tipo::DataHora => "DATAHORA",
    }
}

/// Valor para mostrar (`None` = NULL). Volta ao banco com `CAST(texto AS tipo)`.
pub fn texto(v: &Valor) -> Option<String> {
    Some(match v {
        Valor::Nulo => return None,
        Valor::Texto(t) => t.clone(),
        Valor::Inteiro(i) => i.to_string(),
        Valor::Real(r) => r.to_string(),
        Valor::Decimal(d) => d.to_string(),
        Valor::Booleano(b) => b.to_string(),
        Valor::DataHora(t) => datahora::para_texto(*t),
        Valor::Bytes(b) => {
            let mut s = String::with_capacity(2 + b.len() * 2);
            s.push_str("\\x");
            for x in b {
                s.push_str(&format!("{x:02x}"));
            }
            s
        }
    })
}

fn numerico(v: &Valor) -> bool {
    matches!(v, Valor::Inteiro(_) | Valor::Real(_) | Valor::Decimal(_))
}

fn para_resultado(comando: &str, s: siouxdb::sql::Saida, ms: f64) -> ResultadoSql {
    let mut numericas = vec![false; s.colunas.len()];
    let mut vistas = vec![false; s.colunas.len()];
    for l in &s.linhas {
        for (i, v) in l.iter().enumerate() {
            if !vistas[i] && !matches!(v, Valor::Nulo) {
                vistas[i] = true;
                numericas[i] = numerico(v);
            }
        }
    }
    let truncado = s.linhas.len() > LINHAS_MAXIMAS;
    ResultadoSql {
        comando: comando.chars().take(80).collect(),
        colunas: s.colunas,
        numericas,
        linhas: s
            .linhas
            .iter()
            .take(LINHAS_MAXIMAS)
            .map(|l| l.iter().map(texto).collect())
            .collect(),
        afetadas: s.afetadas,
        ultimo_id: s.ultimo_id,
        truncado,
        ms,
    }
}

/// Tabelas, colunas e índices (as tabelas do sistema ficam de fora).
pub fn objetos(b: &Bd) -> Result<Vec<TabelaInfo>, String> {
    let l = b.ler().map_err(|e| e.to_string())?;
    let mut v: Vec<TabelaInfo> = catalogo::tabelas(&l)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|t| {
            let d = t.def();
            let colunas: Vec<ColunaInfo> = d
                .colunas
                .iter()
                .enumerate()
                .map(|(i, c)| ColunaInfo {
                    nome: c.nome.clone(),
                    tipo: nome_tipo(c.tipo).into(),
                    chave: d.chave.contains(&i),
                    nao_nulo: c.nao_nulo,
                    auto: d.auto == Some(i),
                    padrao: match &c.padrao {
                        Padrao::Valor(v) => texto(v),
                        Padrao::Nenhum => None,
                        Padrao::Agora => Some("agora".into()),
                    },
                })
                .collect();
            let indices = d
                .indices
                .iter()
                .map(|x| IndiceInfo {
                    nome: x.nome.clone(),
                    colunas: x
                        .colunas
                        .iter()
                        .map(|&i| d.colunas[i].nome.clone())
                        .collect(),
                    unico: x.unico,
                })
                .collect();
            TabelaInfo {
                ddl: ddl(&d.nome, &colunas),
                nome: d.nome.clone(),
                colunas,
                indices,
            }
        })
        .collect();
    v.sort_by(|a, b| a.nome.cmp(&b.nome));
    Ok(v)
}

fn ddl(nome: &str, colunas: &[ColunaInfo]) -> String {
    let mut partes: Vec<String> = colunas
        .iter()
        .map(|c| {
            let mut s = format!(
                "  {} {}",
                citar(&c.nome),
                if c.auto { "SERIAL" } else { &c.tipo }
            );
            if c.nao_nulo && !c.chave {
                s.push_str(" NOT NULL");
            }
            match c.padrao.as_deref() {
                Some("agora") => s.push_str(" DEFAULT CURRENT_TIMESTAMP"),
                Some(p) if c.tipo == "TEXT" => {
                    s.push_str(&format!(" DEFAULT '{}'", p.replace('\'', "''")))
                }
                Some(p) => s.push_str(&format!(" DEFAULT {p}")),
                None => {}
            }
            s
        })
        .collect();
    let chave: Vec<String> = colunas
        .iter()
        .filter(|c| c.chave)
        .map(|c| citar(&c.nome))
        .collect();
    if !chave.is_empty() {
        partes.push(format!("  PRIMARY KEY ({})", chave.join(", ")));
    }
    format!("CREATE TABLE {} (\n{}\n)", citar(nome), partes.join(",\n"))
}

/// Roda o texto do editor. Só leitura: numa foto do banco. Com escrita: numa transação,
/// confirmada só se todos os comandos derem certo (senão nada vale).
pub fn executar(b: &Bd, sql: &str) -> Result<Vec<ResultadoSql>, String> {
    let inicio = Instant::now();
    let ms = || inicio.elapsed().as_secs_f64() * 1000.0;
    let rotulo = sql.trim();
    if siouxdb::sql::somente_leitura(sql).map_err(|e| e.to_string())? {
        let l = b.ler().map_err(|e| e.to_string())?;
        let saidas = siouxdb::sql::consultar_todos(&l, sql, &[]).map_err(|e| e.to_string())?;
        let t = ms();
        return Ok(saidas
            .into_iter()
            .map(|s| para_resultado(rotulo, s, t))
            .collect());
    }
    let mut tx = b.escrever().map_err(|e| e.to_string())?;
    let saidas =
        siouxdb::sql::executar(&mut tx, sql, &[]).map_err(|e| format!("{e} (nada foi gravado)"))?;
    tx.confirmar().map_err(|e| e.to_string())?;
    let t = ms();
    Ok(saidas
        .into_iter()
        .map(|s| para_resultado(rotulo, s, t))
        .collect())
}

fn info_tabela(b: &Bd, nome: &str) -> Result<TabelaInfo, String> {
    objetos(b)?
        .into_iter()
        .find(|t| t.nome == nome)
        .ok_or_else(|| format!("a tabela \"{nome}\" não existe"))
}

/// Uma página da tabela, com filtro, ordem e `AS OF` opcionais.
pub fn pagina(b: &Bd, p: &PedidoPagina) -> Result<Pagina, String> {
    let t = info_tabela(b, &p.tabela)?;
    let mut de = citar(&t.nome);
    if let Some(lsn) = p.como_estava {
        de.push_str(&format!(" AS OF {lsn}"));
    }
    let onde = match p.filtro.as_deref().map(str::trim) {
        Some(f) if !f.is_empty() => format!(" WHERE {f}"),
        _ => String::new(),
    };
    let ordem = match p.ordem.as_deref() {
        Some(c) => {
            if !t.colunas.iter().any(|x| x.nome == c) {
                return Err(format!("a tabela não tem a coluna \"{c}\""));
            }
            format!(
                " ORDER BY {}{}",
                citar(c),
                if p.desc { " DESC" } else { "" }
            )
        }
        None => String::new(),
    };
    let limite = p.limite.unwrap_or(200).clamp(1, LINHAS_MAXIMAS as u64);
    let l = b.ler().map_err(|e| e.to_string())?;
    let inicio = Instant::now();
    let sql = format!(
        "SELECT * FROM {de}{onde}{ordem} LIMIT {limite} OFFSET {}",
        p.deslocamento
    );
    let s = siouxdb::sql::consultar(&l, &sql, &[]).map_err(|e| e.to_string())?;
    let ms = inicio.elapsed().as_secs_f64() * 1000.0;
    let total = match siouxdb::sql::consultar(&l, &format!("SELECT COUNT(*) FROM {de}{onde}"), &[])
        .map_err(|e| e.to_string())?
        .linhas
        .first()
        .and_then(|x| x.first())
    {
        Some(Valor::Inteiro(n)) => *n as u64,
        _ => 0,
    };
    let mut resultado = para_resultado(&sql, s, ms);
    // Tipos vêm da tabela (vale também com a página vazia ou toda NULL).
    resultado.numericas = t
        .colunas
        .iter()
        .map(|c| matches!(c.tipo.as_str(), "INTEGER" | "REAL" | "DECIMAL"))
        .collect();
    Ok(Pagina {
        resultado,
        total,
        chave: t
            .colunas
            .iter()
            .enumerate()
            .filter(|(_, c)| c.chave)
            .map(|(i, _)| i)
            .collect(),
    })
}

/// `"col" = CAST(? AS tipo)` (ou `IS NULL`) para a chave da linha.
fn condicao_chave(
    t: &TabelaInfo,
    chave: &[Option<String>],
    params: &mut Vec<Valor>,
) -> Result<String, String> {
    let cols: Vec<&ColunaInfo> = t.colunas.iter().filter(|c| c.chave).collect();
    if cols.is_empty() {
        return Err("tabela sem chave primária: edite pelo editor SQL".into());
    }
    if cols.len() != chave.len() {
        return Err("chave da linha incompleta".into());
    }
    let mut partes = Vec::new();
    for (c, v) in cols.iter().zip(chave) {
        if c.tipo == "BYTES" {
            return Err("chave do tipo BYTES: edite pelo editor SQL".into());
        }
        match v {
            Some(v) => {
                params.push(Valor::Texto(v.clone()));
                partes.push(format!("{} = CAST(? AS {})", citar(&c.nome), c.tipo));
            }
            None => return Err("chave primária não pode ser NULL".into()),
        }
    }
    Ok(partes.join(" AND "))
}

fn valor_para(c: &ColunaInfo, v: &Option<String>, params: &mut Vec<Valor>) -> String {
    match v {
        None => "NULL".into(),
        Some(t) => {
            params.push(Valor::Texto(t.clone()));
            format!("CAST(? AS {})", c.tipo)
        }
    }
}

fn gravar(b: &Bd, sql: &str, params: &[Valor]) -> Result<siouxdb::sql::Saida, String> {
    let mut tx = b.escrever().map_err(|e| e.to_string())?;
    let mut s = siouxdb::sql::executar(&mut tx, sql, params).map_err(|e| e.to_string())?;
    tx.confirmar().map_err(|e| e.to_string())?;
    Ok(s.remove(0))
}

/// Troca o valor de uma célula (a linha é achada pela chave primária).
pub fn gravar_celula(
    b: &Bd,
    tabela: &str,
    chave: &[Option<String>],
    coluna: &str,
    valor: Option<String>,
) -> Result<Vec<Option<String>>, String> {
    let t = info_tabela(b, tabela)?;
    let c = t
        .colunas
        .iter()
        .find(|c| c.nome == coluna)
        .ok_or_else(|| format!("a tabela não tem a coluna \"{coluna}\""))?;
    let mut params = Vec::new();
    let novo = valor_para(c, &valor, &mut params);
    let onde = condicao_chave(&t, chave, &mut params)?;
    let s = gravar(
        b,
        &format!(
            "UPDATE {} SET {} = {novo} WHERE {onde} RETURNING *",
            citar(&t.nome),
            citar(&c.nome)
        ),
        &params,
    )?;
    match s.linhas.first() {
        Some(l) => Ok(l.iter().map(texto).collect()),
        None => Err("a linha não existe mais (foi apagada ou a chave mudou)".into()),
    }
}

/// Insere uma linha (colunas não informadas ficam com o padrão).
pub fn inserir_linha(
    b: &Bd,
    tabela: &str,
    valores: &[(String, Option<String>)],
) -> Result<Vec<Option<String>>, String> {
    let t = info_tabela(b, tabela)?;
    let mut params = Vec::new();
    let mut nomes = Vec::new();
    let mut exprs = Vec::new();
    for (nome, v) in valores {
        let c = t
            .colunas
            .iter()
            .find(|c| &c.nome == nome)
            .ok_or_else(|| format!("a tabela não tem a coluna \"{nome}\""))?;
        nomes.push(citar(&c.nome));
        exprs.push(valor_para(c, v, &mut params));
    }
    let sql = if nomes.is_empty() {
        return Err("informe pelo menos uma coluna".into());
    } else {
        format!(
            "INSERT INTO {} ({}) VALUES ({}) RETURNING *",
            citar(&t.nome),
            nomes.join(", "),
            exprs.join(", ")
        )
    };
    let s = gravar(b, &sql, &params)?;
    Ok(s.linhas
        .first()
        .map(|l| l.iter().map(texto).collect())
        .unwrap_or_default())
}

/// Apaga as linhas das chaves dadas (numa transação só). Devolve quantas.
pub fn apagar_linhas(b: &Bd, tabela: &str, chaves: &[Vec<Option<String>>]) -> Result<u64, String> {
    let t = info_tabela(b, tabela)?;
    let mut tx = b.escrever().map_err(|e| e.to_string())?;
    let mut n = 0;
    for chave in chaves {
        let mut params = Vec::new();
        let onde = condicao_chave(&t, chave, &mut params)?;
        let s = siouxdb::sql::executar(
            &mut tx,
            &format!("DELETE FROM {} WHERE {onde}", citar(&t.nome)),
            &params,
        )
        .map_err(|e| format!("{e} (nada foi apagado)"))?;
        n += s[0].afetadas;
    }
    tx.confirmar().map_err(|e| e.to_string())?;
    Ok(n)
}

#[cfg(test)]
mod testes {
    use super::*;
    use siouxdb::transacoes::Config;

    fn banco(nome: &str) -> (Bd, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("studio-dados-{}-{nome}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let c = dir.join("t.sdb");
        let b = siouxdb::abrir_ou_criar(&c, None, Config::default()).unwrap();
        (b, dir)
    }

    #[test]
    fn editor_navegacao_e_edicao() {
        let (b, dir) = banco("a");
        let r = executar(
            &b,
            "CREATE TABLE clientes (id SERIAL PRIMARY KEY, nome TEXT NOT NULL, saldo DECIMAL DEFAULT 0, criado DATAHORA DEFAULT CURRENT_TIMESTAMP);
             CREATE INDEX clientes_nome ON clientes (nome);
             INSERT INTO clientes (nome, saldo) VALUES ('Ana', 10.5), ('Bia', NULL), ('Caio', 3)",
        )
        .unwrap();
        assert_eq!(r.len(), 3);
        assert_eq!(r[2].afetadas, 3);

        let o = objetos(&b).unwrap();
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].indices[0].colunas, ["nome"]);
        assert!(o[0].colunas[0].auto && o[0].colunas[0].chave);
        assert!(
            o[0].ddl.contains("\"id\" SERIAL") && o[0].ddl.contains("DEFAULT CURRENT_TIMESTAMP")
        );

        let r = executar(&b, "SELECT nome, saldo FROM clientes ORDER BY id").unwrap();
        assert_eq!(r[0].linhas[1], vec![Some("Bia".into()), None]);
        assert_eq!(r[0].numericas, [false, true]);
        assert!(executar(&b, "SELECT nada FROM clientes").is_err());
        // Erro no meio: nada vale.
        let e = executar(&b, "INSERT INTO clientes (nome) VALUES ('X'); SELECT 1 / 0").unwrap_err();
        assert!(e.contains("nada foi gravado"), "{e}");
        assert_eq!(
            executar(&b, "SELECT COUNT(*) FROM clientes").unwrap()[0].linhas[0][0].as_deref(),
            Some("3")
        );

        let p = pagina(
            &b,
            &PedidoPagina {
                tabela: "clientes".into(),
                filtro: Some("saldo IS NOT NULL".into()),
                ordem: Some("saldo".into()),
                desc: true,
                limite: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(p.total, 2);
        assert_eq!(p.chave, [0]);
        assert_eq!(p.resultado.linhas[0][1].as_deref(), Some("Ana"));

        // Editar: texto vira o tipo da coluna; valor errado dá erro e não grava.
        let l = gravar_celula(
            &b,
            "clientes",
            &[Some("2".into())],
            "saldo",
            Some("7.25".into()),
        )
        .unwrap();
        assert_eq!(l[2].as_deref(), Some("7.25"));
        assert!(
            gravar_celula(
                &b,
                "clientes",
                &[Some("2".into())],
                "saldo",
                Some("abc".into())
            )
            .is_err()
        );
        let l = gravar_celula(&b, "clientes", &[Some("2".into())], "saldo", None).unwrap();
        assert_eq!(l[2], None);
        // Data volta pelo mesmo texto que foi mostrado.
        let criado = l[3].clone();
        let l = gravar_celula(
            &b,
            "clientes",
            &[Some("2".into())],
            "criado",
            criado.clone(),
        )
        .unwrap();
        assert_eq!(l[3], criado);
        assert!(
            gravar_celula(
                &b,
                "clientes",
                &[Some("99".into())],
                "nome",
                Some("x".into())
            )
            .is_err()
        );

        let nova = inserir_linha(&b, "clientes", &[("nome".into(), Some("Duda".into()))]).unwrap();
        assert_eq!(nova[0].as_deref(), Some("4"));
        assert_eq!(nova[2].as_deref(), Some("0"), "padrão da coluna");
        assert_eq!(
            apagar_linhas(
                &b,
                "clientes",
                &[vec![Some("1".into())], vec![Some("4".into())]]
            )
            .unwrap(),
            2
        );

        // AS OF: antes de apagar.
        let est = b.estatisticas();
        let p = pagina(
            &b,
            &PedidoPagina {
                tabela: "clientes".into(),
                como_estava: Some(est.lsn_escrito - 1),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            p.total, 4,
            "uma confirmação antes, as duas apagadas ainda existiam"
        );
        drop(b);
        let _ = std::fs::remove_dir_all(dir);
    }
}
