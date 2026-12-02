//! Planejador simples e execução.

use crate::avaliar::{
    Acumulador, Ctx, avaliar, coletar_agregados, conferir_colunas, decimal_de, ordem_total, passa,
    resolver_coluna, tem_agregado, tem_coluna, trocar_agregados,
};
use crate::erro::{ErroSql, semantica};
use crate::memoria::{Orcamento, tamanho_linha};
use crate::parser::{ColDef, Comando, Conflito, Expr, Item, Op, Selecao, analisar};
use crate::{Resultado, Saida};
use siouxdb_catalogo::catalogo;
use siouxdb_catalogo::valor::codificar_chave;
use siouxdb_catalogo::{
    Coluna, Decimal, ErroCatalogo, Padrao, Tabela, Tipo, Valor, datahora, fim_do_prefixo,
};
use siouxdb_transacoes::{Paginas, PaginasMut};

/// Como as linhas da tabela vão ser lidas.
enum Acesso {
    /// Uma linha, pela chave primária completa.
    Ponto(Vec<u8>),
    /// Faixa da chave primária.
    FaixaChave(Option<Vec<u8>>, Option<Vec<u8>>),
    /// Faixa de um índice secundário (posição do índice).
    Indice(usize, Option<Vec<u8>>, Option<Vec<u8>>),
    /// A tabela toda.
    Tudo,
}

fn descrever(a: &Acesso, t: &Tabela) -> String {
    match a {
        Acesso::Ponto(_) => "busca pela chave primária".into(),
        Acesso::FaixaChave(..) => "faixa da chave primária".into(),
        Acesso::Indice(i, ..) => format!("índice {}", t.def().indices[*i].nome),
        Acesso::Tudo => "varredura completa".into(),
    }
}

fn conjuncoes(e: &Expr) -> Vec<&Expr> {
    match e {
        Expr::Bin(Op::E, a, b) => {
            let mut v = conjuncoes(a);
            v.extend(conjuncoes(b));
            v
        }
        outro => vec![outro],
    }
}

/// Valor de uma expressão sem colunas (literal, parâmetro, conta).
fn constante(e: &Expr, params: &[Valor]) -> Option<Valor> {
    if tem_coluna(e) || tem_agregado(e) {
        return None;
    }
    avaliar(
        e,
        &Ctx {
            nomes: &[],
            linha: &[],
            params,
        },
    )
    .ok()
}

/// O valor no tipo da coluna, para entrar na chave codificada (só se não mudar a ordem).
fn no_tipo(v: Valor, tipo: Tipo) -> Option<Valor> {
    match (v, tipo) {
        (Valor::Inteiro(i), Tipo::Real) => Some(Valor::Real(i as f64)),
        (v @ (Valor::Inteiro(_) | Valor::Real(_)), Tipo::Decimal) => {
            decimal_de(&v).map(Valor::Decimal)
        }
        (Valor::Texto(t), Tipo::DataHora) => datahora::de_texto(&t).map(Valor::DataHora),
        (v, t) if v.tipo() == Some(t) => Some(v),
        _ => None,
    }
}

/// Predicados simples "coluna op constante" das conjunções do WHERE.
/// Predicados "coluna op constante" das conjunções de `onde`. `posicao` diz a qual coluna
/// da tabela o nome se refere (ou `None` se for de outra tabela).
fn predicados(
    t: &Tabela,
    onde: Option<&Expr>,
    params: &[Valor],
    posicao: &dyn Fn(&str) -> Option<usize>,
) -> Vec<(usize, Op, Valor)> {
    let mut v = Vec::new();
    let Some(onde) = onde else { return v };
    let inverter = |op: Op| match op {
        Op::Menor => Op::Maior,
        Op::MenorIgual => Op::MaiorIgual,
        Op::Maior => Op::Menor,
        Op::MaiorIgual => Op::MenorIgual,
        o => o,
    };
    for c in conjuncoes(onde) {
        let mut empurrar = |col: &str, op: Op, e: &Expr| {
            if let (Some(i), Some(k)) = (posicao(col), constante(e, params)) {
                if let Some(k) = no_tipo(k, t.def().colunas[i].tipo) {
                    v.push((i, op, k));
                }
            }
        };
        match c {
            Expr::Bin(
                op @ (Op::Igual | Op::Menor | Op::MenorIgual | Op::Maior | Op::MaiorIgual),
                a,
                b,
            ) => match (&**a, &**b) {
                (Expr::Coluna(col), k) => empurrar(col, *op, k),
                (k, Expr::Coluna(col)) => empurrar(col, inverter(*op), k),
                _ => {}
            },
            Expr::Entre(a, de, ate, false) => {
                if let Expr::Coluna(col) = &**a {
                    empurrar(col, Op::MaiorIgual, de);
                    empurrar(col, Op::MenorIgual, ate);
                }
            }
            _ => {}
        }
    }
    v
}

/// Limites de bytes para as colunas `cols` (de um índice ou da chave): prefixo de
/// igualdades + faixa na coluna seguinte. Devolve (quantas igualdades, tem faixa, início, fim).
#[allow(clippy::type_complexity)]
fn limites(
    cols: &[usize],
    preds: &[(usize, Op, Valor)],
) -> Option<(usize, bool, Option<Vec<u8>>, Option<Vec<u8>>)> {
    let mut iguais = Vec::new();
    for c in cols {
        match preds.iter().find(|(p, op, _)| p == c && *op == Op::Igual) {
            Some((_, _, v)) => iguais.push(v.clone()),
            None => break,
        }
    }
    let prefixo = codificar_chave(&iguais).ok()?;
    let mut inicio = (!iguais.is_empty()).then(|| prefixo.clone());
    let mut fim = (!iguais.is_empty()).then(|| fim_do_prefixo(&prefixo));
    let mut faixa = false;
    if let Some(prox) = cols.get(iguais.len()) {
        for (_, op, v) in preds.iter().filter(|(p, ..)| p == prox) {
            let mut k = prefixo.clone();
            k.extend(codificar_chave(std::slice::from_ref(v)).ok()?);
            match op {
                Op::MaiorIgual if inicio.as_ref().is_none_or(|i| *i <= k) => inicio = Some(k),
                Op::Maior => inicio = Some(fim_do_prefixo(&k)),
                Op::Menor => fim = Some(k),
                Op::MenorIgual => fim = Some(fim_do_prefixo(&k)),
                _ => continue,
            }
            faixa = true;
        }
    }
    if iguais.is_empty() && !faixa {
        return None;
    }
    Some((iguais.len(), faixa, inicio, fim))
}

/// Posição da coluna na tabela, aceitando `tabela.coluna`.
fn posicao_simples(t: &Tabela, c: &str) -> Option<usize> {
    let c = c.rsplit_once('.').map_or(c, |(_, r)| r);
    t.def().colunas.iter().position(|x| x.nome == c)
}

fn planejar(t: &Tabela, onde: Option<&Expr>, params: &[Valor], lsn: u64) -> Acesso {
    let preds = predicados(t, onde, params, &|c| posicao_simples(t, c));
    planejar_preds(t, preds, lsn)
}

fn planejar_preds(t: &Tabela, preds: Vec<(usize, Op, Valor)>, lsn: u64) -> Acesso {
    if preds.is_empty() {
        return Acesso::Tudo;
    }
    let d = t.def();
    let mut melhor: Option<(usize, Acesso)> = None;
    if let Some((iguais, faixa, ini, fim)) = limites(&d.chave, &preds) {
        if iguais == d.chave.len() {
            return Acesso::Ponto(ini.expect("prefixo com todas as colunas"));
        }
        melhor = Some((
            iguais * 2 + usize::from(faixa),
            Acesso::FaixaChave(ini, fim),
        ));
    }
    // Índice secundário guarda o estado atual: não serve para "como estava".
    if lsn == u64::MAX {
        for (i, idx) in d.indices.iter().enumerate() {
            if let Some((iguais, faixa, ini, fim)) = limites(&idx.colunas, &preds) {
                let nota = iguais * 2 + usize::from(faixa);
                if melhor.as_ref().is_none_or(|(m, _)| nota > *m) {
                    melhor = Some((nota, Acesso::Indice(i, ini, fim)));
                }
            }
        }
    }
    melhor.map_or(Acesso::Tudo, |(_, a)| a)
}

/// Colunas (posições) que uma expressão usa; `None` se alguma não for coluna da tabela.
fn colunas_da_expr(e: &Expr, nomes: &[String], v: &mut Vec<usize>) -> Option<()> {
    let mut r = |x: &Expr| colunas_da_expr(x, nomes, v);
    match e {
        Expr::Coluna(c) => {
            let i = resolver_coluna(nomes, c).ok()?;
            v.push(i);
        }
        Expr::Funcao(_, args, _) => args.iter().try_for_each(&mut r)?,
        Expr::Nao(a) | Expr::Negativo(a) | Expr::EhNulo(a, _) => r(a)?,
        Expr::Bin(_, a, b) | Expr::Como(a, b, _) => {
            r(a)?;
            r(b)?;
        }
        Expr::Em(a, l, _) => {
            r(a)?;
            l.iter().try_for_each(&mut r)?;
        }
        Expr::Entre(a, b, c, _) => {
            r(a)?;
            r(b)?;
            r(c)?;
        }
        _ => {}
    }
    Some(())
}

/// Colunas da tabela que um SELECT usa (`None` = todas, ou não dá para saber).
fn colunas_usadas(s: &Selecao, nomes: &[String]) -> Option<Vec<usize>> {
    let mut v = Vec::new();
    for item in &s.itens {
        match item {
            Item::Tudo => return None,
            Item::Expr(e, _) => colunas_da_expr(e, nomes, &mut v)?,
        }
    }
    for e in s
        .onde
        .iter()
        .chain(&s.agrupar)
        .chain(&s.tendo)
        .chain(s.ordem.iter().map(|(e, _)| e))
    {
        colunas_da_expr(e, nomes, &mut v)?;
    }
    Some(v)
}

/// O índice `i` sozinho responde (todas as colunas usadas estão nele ou na chave primária,
/// nenhuma é REAL, e é o estado atual)?
fn indice_cobre(t: &Tabela, i: usize, lsn: u64, usadas: Option<&[usize]>) -> bool {
    let (Some(usadas), Some(idx)) = (usadas, t.def().indices.get(i)) else {
        return false;
    };
    lsn == u64::MAX
        && usadas.iter().all(|c| {
            (idx.colunas.contains(c) || t.def().chave.contains(c))
                && t.def().colunas[*c].tipo != Tipo::Real
        })
}

/// Passa cada linha (antes do filtro) para `f`; `f` devolve `false` para parar. Com
/// `usadas` (as colunas de que quem chama precisa), um índice que cobre todas é lido
/// sozinho, sem ir à tabela; as outras colunas chegam NULL.
fn percorrer<P: Paginas + ?Sized>(
    p: &P,
    t: &Tabela,
    acesso: &Acesso,
    lsn: u64,
    usadas: Option<&[usize]>,
    f: &mut dyn FnMut(Vec<Valor>) -> Resultado<bool>,
) -> Resultado<()> {
    // Colunas fora de `usadas` chegam NULL: quem chama não olha para elas.
    let quer = usadas.map(|u| {
        let mut q = vec![false; t.def().colunas.len()];
        for &c in u {
            q[c] = true;
        }
        q
    });
    match acesso {
        Acesso::Indice(i, ini, fim) if indice_cobre(t, *i, lsn, usadas) => {
            let mut v = t.varrer_indice(p, *i, ini.as_deref(), fim.as_deref())?;
            while let Some(l) = v.proxima()? {
                if !f(l)? {
                    break;
                }
            }
        }
        Acesso::Ponto(k) => {
            if let Some(l) = t.obter_por_bytes_parcial(p, k, lsn, quer.as_deref())? {
                f(l)?;
            }
        }
        Acesso::FaixaChave(..) | Acesso::Tudo => {
            let (ini, fim) = match acesso {
                Acesso::FaixaChave(i, f) => (i.as_deref(), f.as_deref()),
                _ => (None, None),
            };
            let mut v = t.varrer_bytes(p, ini, fim, lsn)?.so_colunas(quer);
            while let Some(l) = v.proxima()? {
                if !f(l)? {
                    break;
                }
            }
        }
        Acesso::Indice(i, ini, fim) => {
            // Cada chave do índice desce a árvore da tabela: lembrar as páginas de cima poupa
            // o caminho do cache.
            let lp = siouxdb_transacoes::Lembra::novo(p);
            for pk in t.buscar_no_indice(&lp, *i, ini.as_deref(), fim.as_deref())? {
                if let Some(l) = t.obter_por_bytes_parcial(&lp, &pk, lsn, quer.as_deref())? {
                    if !f(l)? {
                        break;
                    }
                }
            }
        }
    }
    Ok(())
}

fn inteiro_constante(e: &Option<Expr>, params: &[Valor], o_que: &str) -> Resultado<Option<u64>> {
    match e {
        None => Ok(None),
        Some(e) => match constante(e, params) {
            Some(Valor::Inteiro(i)) if i >= 0 => Ok(Some(i as u64)),
            _ => semantica(format!("{o_que} precisa ser um inteiro >= 0")),
        },
    }
}

/// Quem recebe as linhas de uma fonte, uma por vez; devolve `false` para parar.
type Consumidor<'a> = dyn FnMut(Vec<Valor>) -> Resultado<bool> + 'a;

/// Nomes das colunas que a fonte do SELECT entrega (sem ler linha nenhuma).
fn nomes_da_fonte<P: Paginas + ?Sized>(
    p: &P,
    s: &Selecao,
) -> Resultado<(Vec<String>, Option<Tabela>)> {
    let Some(nome) = &s.tabela else {
        return Ok((Vec::new(), None));
    };
    let sistema = match nome.as_str() {
        "sys_tabelas" => Some(catalogo::colunas_sys_tabelas()),
        "sys_colunas" => Some(catalogo::colunas_sys_colunas()),
        "sys_indices" => Some(catalogo::colunas_sys_indices()),
        _ => None,
    };
    if let Some(cols) = sistema {
        return Ok((cols.into_iter().map(|c| c.nome).collect(), None));
    }
    if !s.juncoes.is_empty() {
        let nomes = tabelas_da_juncao(p, s)?
            .iter()
            .flat_map(nomes_qualificados)
            .collect();
        return Ok((nomes, None));
    }
    let t = catalogo::tabela_obrigatoria(p, nome)?;
    let nomes = t.def().colunas.iter().map(|c| c.nome.clone()).collect();
    Ok((nomes, Some(t)))
}

/// Fonte de linhas de um SELECT: entrega cada linha (já filtrada pelo WHERE) a `f`, sem
/// juntar nada na memória. Devolve o plano.
fn fonte<P: Paginas + ?Sized>(
    p: &P,
    s: &Selecao,
    params: &[Valor],
    tabela: Option<Tabela>,
    orc: &Orcamento,
    f: &mut Consumidor<'_>,
) -> Resultado<String> {
    let lsn = inteiro_constante(&s.como_estava, params, "AS OF")?.unwrap_or(u64::MAX);
    let Some(nome) = &s.tabela else {
        f(Vec::new())?;
        return Ok("sem tabela".into());
    };
    let sistema = match nome.as_str() {
        "sys_tabelas" => Some((catalogo::colunas_sys_tabelas(), catalogo::sys_tabelas(p)?)),
        "sys_colunas" => Some((catalogo::colunas_sys_colunas(), catalogo::sys_colunas(p)?)),
        "sys_indices" => Some((catalogo::colunas_sys_indices(), catalogo::sys_indices(p)?)),
        _ => None,
    };
    if let Some((cols, linhas)) = sistema {
        let nomes: Vec<String> = cols.into_iter().map(|c| c.nome).collect();
        for l in linhas {
            let passou = s.onde.as_ref().map_or(Ok(true), |o| {
                passa(
                    o,
                    &Ctx {
                        nomes: &nomes,
                        linha: &l,
                        params,
                    },
                )
            })?;
            if passou && !f(l)? {
                break;
            }
        }
        return Ok("tabela do sistema".into());
    }
    if !s.juncoes.is_empty() {
        return fonte_juncao(p, s, params, lsn, orc, f);
    }
    let t = match tabela {
        Some(t) => t,
        None => catalogo::tabela_obrigatoria(p, nome)?,
    };
    let nomes: Vec<String> = t.def().colunas.iter().map(|c| c.nome.clone()).collect();
    if let Some(o) = &s.onde {
        conferir_colunas(o, &nomes, &[])?;
    }
    let acesso = planejar(&t, s.onde.as_ref(), params, lsn);
    let plano = descrever(&acesso, &t);
    let usadas = colunas_usadas(s, &nomes);
    let plano = if let Acesso::Indice(i, ..) = &acesso {
        if indice_cobre(&t, *i, lsn, usadas.as_deref()) {
            format!("{plano} (só o índice)")
        } else {
            plano
        }
    } else {
        plano
    };
    percorrer(p, &t, &acesso, lsn, usadas.as_deref(), &mut |l| {
        let passou = s.onde.as_ref().map_or(Ok(true), |o| {
            passa(
                o,
                &Ctx {
                    nomes: &nomes,
                    linha: &l,
                    params,
                },
            )
        })?;
        if passou { f(l) } else { Ok(true) }
    })?;
    Ok(plano)
}

/// Tabelas de um SELECT com JOIN, com o nome visível (apelido ou nome) de cada uma.
fn tabelas_da_juncao<P: Paginas + ?Sized>(p: &P, s: &Selecao) -> Resultado<Vec<(String, Tabela)>> {
    let nome0 = s.tabela.as_deref().unwrap_or_default();
    let mut tabelas: Vec<(String, Tabela)> = Vec::new();
    let mut declaradas = vec![(nome0, s.apelido.as_deref())];
    declaradas.extend(
        s.juncoes
            .iter()
            .map(|j| (j.tabela.as_str(), j.apelido.as_deref())),
    );
    for (nome, apelido) in &declaradas {
        if nome.starts_with(catalogo::PREFIXO_SISTEMA) {
            return semantica(
                "tabelas do sistema (sys_*) não entram em JOIN; consulte-as sozinhas",
            );
        }
        let visivel = apelido.unwrap_or(nome).to_string();
        if tabelas.iter().any(|(n, _)| *n == visivel) {
            return semantica(format!(
                "a tabela \"{visivel}\" aparece duas vezes; use apelidos (AS x)"
            ));
        }
        tabelas.push((visivel, catalogo::tabela_obrigatoria(p, nome)?));
    }
    Ok(tabelas)
}

fn nomes_qualificados((alias, t): &(String, Tabela)) -> Vec<String> {
    t.def()
        .colunas
        .iter()
        .map(|c| format!("{alias}.{}", c.nome))
        .collect()
}

/// Um JOIN da consulta (a tabela da direita e como ligar).
struct Nivel<'s> {
    alias: String,
    t: Tabela,
    on: &'s Expr,
    esquerda: bool,
    /// Colunas da esquerda + desta tabela.
    juntos: Vec<String>,
    largura_esquerda: usize,
    /// `direita.coluna = <expressão da esquerda>` tiradas do ON.
    ligacoes: Vec<(usize, &'s Expr)>,
    /// A tabela inteira, quando não há busca possível (lida uma vez só).
    materializada: Option<Vec<Vec<Valor>>>,
    descricao: Option<String>,
    /// Colunas desta tabela que a consulta usa (`None` = todas).
    usadas: Option<Vec<usize>>,
}

/// Laço aninhado em fluxo: cada linha da esquerda desce pelos JOINs e, se passar no
/// WHERE, vai direto para quem consome. Só a tabela da direita sem busca fica na memória.
struct Juncao<'a, 's, P: ?Sized> {
    p: &'a P,
    params: &'a [Valor],
    lsn: u64,
    orc: &'a Orcamento,
    niveis: Vec<Nivel<'s>>,
    onde: Option<&'s Expr>,
}

impl<P: Paginas + ?Sized> Juncao<'_, '_, P> {
    /// Linhas combinadas (esquerda + direita) que passam no ON do nível `k`.
    fn pares(&mut self, k: usize, esq: &[Valor]) -> Resultado<Vec<Vec<Valor>>> {
        let (p, params, lsn, orc) = (self.p, self.params, self.lsn, self.orc);
        let n = &mut self.niveis[k];
        let ctx = Ctx {
            nomes: &n.juntos[..n.largura_esquerda],
            linha: esq,
            params,
        };
        let mut preds = Vec::new();
        // Igualdade com NULL nunca é verdadeira: essa linha não casa com nada.
        let mut sem_par = false;
        for (i, e) in &n.ligacoes {
            if let Ok(v) = avaliar(e, &ctx) {
                if matches!(v, Valor::Nulo) {
                    sem_par = true;
                } else if let Some(v) = no_tipo(v, n.t.def().colunas[*i].tipo) {
                    preds.push((*i, Op::Igual, v));
                }
            }
        }
        let acesso = if sem_par {
            Acesso::Ponto(Vec::new())
        } else {
            planejar_preds(&n.t, preds, lsn)
        };
        if !sem_par && !matches!(acesso, Acesso::Tudo) && n.descricao.is_none() {
            n.descricao = Some(descrever(&acesso, &n.t));
        }
        if !sem_par && matches!(acesso, Acesso::Tudo) && n.materializada.is_none() {
            let mut v = Vec::new();
            percorrer(p, &n.t, &acesso, lsn, n.usadas.as_deref(), &mut |l| {
                orc.somar(tamanho_linha(&l))?;
                v.push(l);
                Ok(true)
            })?;
            n.materializada = Some(v);
        }
        let mut saida = Vec::new();
        let (on, juntos) = (n.on, &n.juntos);
        let mut confere = |dir: &[Valor]| -> Resultado<bool> {
            let mut combinada = esq.to_vec();
            combinada.extend_from_slice(dir);
            if passa(
                on,
                &Ctx {
                    nomes: juntos,
                    linha: &combinada,
                    params,
                },
            )? {
                saida.push(combinada);
            }
            Ok(true)
        };
        if sem_par {
            // nada a procurar
        } else if matches!(acesso, Acesso::Tudo) {
            for dir in n.materializada.as_deref().unwrap_or_default() {
                confere(dir)?;
            }
        } else {
            percorrer(p, &n.t, &acesso, lsn, n.usadas.as_deref(), &mut |dir| {
                confere(&dir)
            })?;
        }
        if saida.is_empty() && n.esquerda {
            let mut combinada = esq.to_vec();
            combinada.extend(std::iter::repeat_n(
                Valor::Nulo,
                n.juntos.len() - n.largura_esquerda,
            ));
            saida.push(combinada);
        }
        Ok(saida)
    }

    fn juntar(&mut self, k: usize, linha: Vec<Valor>, f: &mut Consumidor<'_>) -> Resultado<bool> {
        if k == self.niveis.len() {
            if let Some(o) = self.onde {
                let nomes = self
                    .niveis
                    .last()
                    .map(|n| n.juntos.as_slice())
                    .unwrap_or_default();
                if !passa(
                    o,
                    &Ctx {
                        nomes,
                        linha: &linha,
                        params: self.params,
                    },
                )? {
                    return Ok(true);
                }
            }
            return f(linha);
        }
        for par in self.pares(k, &linha)? {
            if !self.juntar(k + 1, par, f)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// SELECT com JOIN: laço aninhado, com busca pela chave ou índice na tabela da direita
/// quando o ON tem `direita.coluna = <algo da esquerda>`; o ON completo e o WHERE são
/// sempre reaplicados, então o plano só muda a velocidade.
fn fonte_juncao<P: Paginas + ?Sized>(
    p: &P,
    s: &Selecao,
    params: &[Valor],
    lsn: u64,
    orc: &Orcamento,
    f: &mut Consumidor<'_>,
) -> Resultado<String> {
    let mut tabelas = tabelas_da_juncao(p, s)?;
    let todos: Vec<String> = tabelas.iter().flat_map(nomes_qualificados).collect();
    if let Some(o) = &s.onde {
        conferir_colunas(o, &todos, &[])?;
    }
    // Colunas usadas (SELECT, WHERE, ORDER BY... e todos os ON), repartidas por tabela.
    let usadas_todas = colunas_usadas(s, &todos).and_then(|mut v| {
        for j in &s.juncoes {
            colunas_da_expr(&j.on, &todos, &mut v)?;
        }
        Some(v)
    });
    let mut usadas_por_tabela = Vec::new();
    let mut inicio = 0;
    for t in &tabelas {
        let largura = t.1.def().colunas.len();
        usadas_por_tabela.push(usadas_todas.as_ref().map(|u| {
            u.iter()
                .filter(|&&c| c >= inicio && c < inicio + largura)
                .map(|c| c - inicio)
                .collect::<Vec<usize>>()
        }));
        inicio += largura;
    }
    let mut usadas_por_tabela = usadas_por_tabela.into_iter();
    let usadas0 = usadas_por_tabela.next().flatten();

    // Tabela da esquerda: o planejador pode usar os predicados do WHERE que são só dela.
    let (alias0, t0) = tabelas.remove(0);
    let outros: Vec<String> = tabelas.iter().flat_map(nomes_qualificados).collect();
    let posicao0 = |c: &str| -> Option<usize> {
        match c.rsplit_once('.') {
            Some((q, r)) if q == alias0 => t0.def().colunas.iter().position(|x| x.nome == r),
            Some(_) => None,
            None if outros
                .iter()
                .any(|n| n.rsplit_once('.').is_some_and(|(_, r)| r == c)) =>
            {
                None
            }
            None => t0.def().colunas.iter().position(|x| x.nome == c),
        }
    };
    let acesso0 = planejar_preds(
        &t0,
        predicados(&t0, s.onde.as_ref(), params, &posicao0),
        lsn,
    );
    let mut plano = vec![format!("{alias0}: {}", descrever(&acesso0, &t0))];

    let mut nomes = nomes_qualificados(&(alias0.clone(), t0.clone()));
    let mut niveis = Vec::new();
    for (j, (alias, t)) in s.juncoes.iter().zip(tabelas) {
        let largura_esquerda = nomes.len();
        let mut juntos = nomes.clone();
        juntos.extend(nomes_qualificados(&(alias.clone(), t.clone())));
        conferir_colunas(&j.on, &juntos, &[])?;
        // Igualdades `direita.col = expr da esquerda` do ON: delas sai a busca.
        let mut ligacoes: Vec<(usize, &Expr)> = Vec::new();
        for c in conjuncoes(&j.on) {
            if let Expr::Bin(Op::Igual, a, b) = c {
                for (lado, outro) in [(a, b), (b, a)] {
                    if let Expr::Coluna(nome) = &**lado {
                        let i = resolver_coluna(&juntos, nome)
                            .ok()
                            .filter(|i| *i >= largura_esquerda);
                        if let Some(i) = i {
                            if conferir_colunas(outro, &nomes, &[]).is_ok() && !tem_agregado(outro)
                            {
                                ligacoes.push((i - largura_esquerda, &**outro));
                            }
                        }
                    }
                }
            }
        }
        nomes = juntos.clone();
        niveis.push(Nivel {
            alias,
            t,
            on: &j.on,
            esquerda: j.esquerda,
            juntos,
            largura_esquerda,
            ligacoes,
            materializada: None,
            descricao: None,
            usadas: usadas_por_tabela.next().flatten(),
        });
    }
    // As buscas na tabela da direita descem sempre pelas mesmas páginas de cima da árvore.
    let lp = siouxdb_transacoes::Lembra::novo(p);
    let mut j = Juncao {
        p: &lp,
        params,
        lsn,
        orc,
        niveis,
        onde: s.onde.as_ref(),
    };
    percorrer(p, &t0, &acesso0, lsn, usadas0.as_deref(), &mut |l| {
        j.juntar(0, l, f)
    })?;
    for n in &j.niveis {
        plano.push(format!(
            "{}: {}",
            n.alias,
            n.descricao.as_deref().unwrap_or("varredura completa")
        ));
    }
    Ok(plano.join("; "))
}

fn nome_saida(e: &Expr, apelido: &Option<String>, i: usize) -> String {
    if let Some(a) = apelido {
        return a.clone();
    }
    match e {
        Expr::Coluna(c) => c
            .rsplit_once('.')
            .map_or(c.as_str(), |(_, r)| r)
            .to_string(),
        Expr::Funcao(f, ..) => f
            .trim_start_matches('#')
            .trim_end_matches("_base")
            .to_string(),
        _ => format!("coluna{}", i + 1),
    }
}

/// Ordena registros (valores de saída, chaves de ordenação) pelo ORDER BY (estável).
fn ordenar(registros: &mut [(Vec<Valor>, Vec<Valor>)], ordem: &[(Expr, bool)]) {
    registros.sort_by(|a, b| {
        for (i, (_, desc)) in ordem.iter().enumerate() {
            let o = ordem_total(&a.1[i], &b.1[i]);
            let o = if *desc { o.reverse() } else { o };
            if o != std::cmp::Ordering::Equal {
                return o;
            }
        }
        std::cmp::Ordering::Equal
    });
}

/// Compara chaves de ordenação pelo ORDER BY; empate fica com quem chegou antes (`seq`).
fn comparar_chaves(
    a: &[Valor],
    seq_a: u64,
    b: &[Valor],
    seq_b: u64,
    ordem: &[(Expr, bool)],
) -> std::cmp::Ordering {
    for (i, (_, desc)) in ordem.iter().enumerate() {
        let o = ordem_total(&a[i], &b[i]);
        let o = if *desc { o.reverse() } else { o };
        if o != std::cmp::Ordering::Equal {
            return o;
        }
    }
    seq_a.cmp(&seq_b)
}

/// Linha guardada no heap do ORDER BY ... LIMIT (o "maior" é o pior).
struct Registro<'a> {
    chave: Vec<Valor>,
    seq: u64,
    saida: Vec<Valor>,
    ordem: &'a [(Expr, bool)],
}

impl Ord for Registro<'_> {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        comparar_chaves(&self.chave, self.seq, &o.chave, o.seq, self.ordem)
    }
}

impl PartialOrd for Registro<'_> {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}

impl PartialEq for Registro<'_> {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o) == std::cmp::Ordering::Equal
    }
}

impl Eq for Registro<'_> {}

/// Um grupo do GROUP BY: a primeira linha (para colunas fora de agregado) e os acumuladores.
struct Grupo {
    primeira: Option<Vec<Valor>>,
    acumuladores: Vec<Acumulador>,
}

/// SELECT com DISTINCT e/ou UNION: cada parte pelo caminho normal, depois tira as repetidas
/// e aplica ORDER BY/LIMIT/OFFSET no resultado inteiro (que fica na memória, no orçamento).
fn selecionar<P: Paginas + ?Sized>(
    p: &P,
    s: &Selecao,
    params: &[Valor],
) -> Resultado<(Saida, String)> {
    if !s.distinto && s.uniao.is_empty() {
        return selecionar_simples(p, s, params);
    }
    let limite = inteiro_constante(&s.limite, params, "LIMIT")?;
    let deslocamento = inteiro_constante(&s.deslocamento, params, "OFFSET")?.unwrap_or(0);
    let orc = Orcamento::novo();
    let mut primeira = s.clone();
    primeira.uniao.clear();
    primeira.limite = None;
    primeira.deslocamento = None;
    if !s.uniao.is_empty() {
        // ORDER BY de UNION é do resultado inteiro (nomes ou posições das colunas).
        primeira.ordem.clear();
    }
    let distinto = primeira.distinto;
    primeira.distinto = false;
    let (mut saida, mut plano) = selecionar_simples(p, &primeira, params)?;
    if distinto {
        tirar_repetidas(&mut saida.linhas);
    }
    for l in &saida.linhas {
        orc.somar(tamanho_linha(l))?;
    }
    for (todas, parte) in &s.uniao {
        let (outra, pl) = selecionar(p, parte, params)?;
        if outra.colunas.len() != saida.colunas.len() {
            return semantica(format!(
                "UNION: a primeira consulta tem {} coluna(s) e outra tem {}",
                saida.colunas.len(),
                outra.colunas.len()
            ));
        }
        for l in &outra.linhas {
            orc.somar(tamanho_linha(l))?;
        }
        saida.linhas.extend(outra.linhas);
        if !todas {
            tirar_repetidas(&mut saida.linhas);
        }
        plano = format!("{plano} UNION {pl}");
    }
    if !s.uniao.is_empty() && !s.ordem.is_empty() {
        let colunas = saida.colunas.clone();
        for (e, _) in &s.ordem {
            if !matches!(e, Expr::Valor(Valor::Inteiro(_))) {
                conferir_colunas(e, &colunas, &[]).map_err(|_| {
                    crate::ErroSql::Semantica(
                        "ORDER BY de UNION usa o nome ou a posição de uma coluna do resultado"
                            .into(),
                    )
                })?;
            }
        }
        let mut registros: Vec<(Vec<Valor>, Vec<Valor>)> = Vec::new();
        for linha in std::mem::take(&mut saida.linhas) {
            let chave = s
                .ordem
                .iter()
                .map(|(e, _)| match e {
                    Expr::Valor(Valor::Inteiro(n)) => linha
                        .get((*n as usize).wrapping_sub(1))
                        .cloned()
                        .ok_or_else(|| {
                            crate::ErroSql::Semantica(format!(
                                "ORDER BY {n}: não existe a coluna {n} no resultado"
                            ))
                        }),
                    e => avaliar(
                        e,
                        &Ctx {
                            nomes: &colunas,
                            linha: &linha,
                            params,
                        },
                    ),
                })
                .collect::<Resultado<Vec<Valor>>>()?;
            registros.push((linha, chave));
        }
        ordenar(&mut registros, &s.ordem);
        saida.linhas = registros.into_iter().map(|(l, _)| l).collect();
    }
    saida.linhas = saida
        .linhas
        .into_iter()
        .skip(deslocamento as usize)
        .take(limite.map_or(usize::MAX, |l| l as usize))
        .collect();
    Ok((saida, plano))
}

/// Tira as linhas repetidas, ficando a primeira de cada (a ordem não muda).
fn tirar_repetidas(linhas: &mut Vec<Vec<Valor>>) {
    let mut vistas = std::collections::HashSet::new();
    linhas.retain(|l| {
        // Igualdade de SQL: 1 e 1.0 são o mesmo número.
        let normal: Vec<Valor> = l
            .iter()
            .map(|v| match v {
                Valor::Inteiro(_) | Valor::Real(_) => {
                    decimal_de(v).map_or(v.clone(), Valor::Decimal)
                }
                outro => outro.clone(),
            })
            .collect();
        vistas
            .insert(codificar_chave(&normal).unwrap_or_else(|_| format!("{normal:?}").into_bytes()))
    });
}

/// RETURNING: nomes das colunas e conferência, antes de gravar qualquer coisa.
fn preparar_retorno(itens: &[Item], nomes: &[String]) -> Resultado<Vec<String>> {
    let mut colunas = Vec::new();
    for (i, item) in itens.iter().enumerate() {
        match item {
            Item::Tudo => colunas.extend(nomes.iter().cloned()),
            Item::Expr(e, apelido) => {
                if tem_agregado(e) {
                    return semantica("RETURNING não aceita agregados");
                }
                conferir_colunas(e, nomes, &[])?;
                colunas.push(nome_saida(e, apelido, i));
            }
        }
    }
    Ok(colunas)
}

/// RETURNING de uma linha gravada (ou removida).
fn linha_de_retorno(
    itens: &[Item],
    nomes: &[String],
    linha: &[Valor],
    params: &[Valor],
) -> Resultado<Vec<Valor>> {
    let ctx = Ctx {
        nomes,
        linha,
        params,
    };
    let mut v = Vec::new();
    for item in itens {
        match item {
            Item::Tudo => v.extend(linha.iter().cloned()),
            Item::Expr(e, _) => v.push(avaliar(e, &ctx)?),
        }
    }
    Ok(v)
}

/// Troca as subconsultas do comando pelo resultado delas (constantes), antes de executar.
/// Só subconsulta independente: a que usa coluna da consulta de fora dá erro claro.
fn resolver_subconsultas<P: Paginas + ?Sized>(
    p: &P,
    c: &Comando,
    params: &[Valor],
) -> Resultado<Option<Comando>> {
    let mut tem = false;
    let mut c2 = c.clone();
    for e in exprs_do_comando(&mut c2) {
        tem |= crate::parser::tem_subconsulta(e);
    }
    if !tem {
        return Ok(None);
    }
    for e in exprs_do_comando(&mut c2) {
        resolver_expr(p, e, params)?;
    }
    Ok(Some(c2))
}

fn exprs_da_selecao(s: &mut Selecao) -> Vec<&mut Expr> {
    let mut v: Vec<&mut Expr> = Vec::new();
    for i in &mut s.itens {
        if let Item::Expr(e, _) = i {
            v.push(e);
        }
    }
    for j in &mut s.juncoes {
        v.push(&mut j.on);
    }
    v.extend(s.como_estava.iter_mut());
    v.extend(s.onde.iter_mut());
    v.extend(s.agrupar.iter_mut());
    v.extend(s.tendo.iter_mut());
    v.extend(s.ordem.iter_mut().map(|(e, _)| e));
    v.extend(s.limite.iter_mut());
    v.extend(s.deslocamento.iter_mut());
    for (_, parte) in &mut s.uniao {
        v.extend(exprs_da_selecao(parte));
    }
    v
}

fn itens_mut(r: &mut Option<Vec<Item>>) -> Vec<&mut Expr> {
    r.iter_mut()
        .flatten()
        .filter_map(|i| match i {
            Item::Expr(e, _) => Some(e),
            Item::Tudo => None,
        })
        .collect()
}

fn exprs_do_comando(c: &mut Comando) -> Vec<&mut Expr> {
    let itens = itens_mut;
    match c {
        Comando::Selecionar(s) | Comando::Explicar(s) => exprs_da_selecao(s),
        Comando::Inserir {
            linhas,
            conflito,
            retornando,
            ..
        } => {
            let mut v: Vec<&mut Expr> = linhas.iter_mut().flatten().collect();
            if let Conflito::Atualizar { mudancas, onde } = conflito {
                v.extend(mudancas.iter_mut().map(|(_, e)| e));
                v.extend(onde.iter_mut());
            }
            v.extend(itens(retornando));
            v
        }
        Comando::Atualizar {
            mudancas,
            onde,
            retornando,
            ..
        } => {
            let mut v: Vec<&mut Expr> = mudancas.iter_mut().map(|(_, e)| e).collect();
            v.extend(onde.iter_mut());
            v.extend(itens(retornando));
            v
        }
        Comando::Remover {
            onde, retornando, ..
        } => {
            let mut v: Vec<&mut Expr> = onde.iter_mut().collect();
            v.extend(itens(retornando));
            v
        }
        _ => Vec::new(),
    }
}

/// Colunas com prefixo (`x.col`) usadas na seleção, fora das subconsultas dela.
fn prefixos_usados(s: &Selecao) -> Vec<(String, String)> {
    fn andar(e: &Expr, v: &mut Vec<(String, String)>) {
        if let Expr::Coluna(c) = e {
            if let Some((q, r)) = c.rsplit_once('.') {
                v.push((q.to_string(), r.to_string()));
            }
        }
        let mut e = e.clone();
        for f in crate::parser::filhos_mut(&mut e) {
            andar(f, v);
        }
    }
    let mut s = s.clone();
    let mut v = Vec::new();
    for e in exprs_da_selecao(&mut s) {
        andar(e, &mut v);
    }
    v
}

fn resolver_expr<P: Paginas + ?Sized>(p: &P, e: &mut Expr, params: &[Valor]) -> Resultado<()> {
    let rodar = |s: &Selecao| -> Resultado<Saida> {
        // `c1.cidade` com `c1` da consulta de fora seria lido como a coluna da própria
        // subconsulta (resultado errado sem aviso): recusa antes de rodar.
        let mut proprias: Vec<&str> = Vec::new();
        proprias.extend(s.tabela.as_deref());
        proprias.extend(s.apelido.as_deref());
        for j in &s.juncoes {
            proprias.push(&j.tabela);
            proprias.extend(j.apelido.as_deref());
        }
        if let Some((q, r)) = prefixos_usados(s)
            .into_iter()
            .find(|(q, _)| !proprias.contains(&q.as_str()))
        {
            return semantica(format!(
                "a subconsulta usa {q}.{r}, da consulta de fora: subconsulta correlacionada ainda não é suportada (use JOIN)"
            ));
        }
        // Pelo caminho completo: subconsulta dentro da subconsulta também é resolvida.
        consultar_comando(p, &Comando::Selecionar(s.clone()), params).map_err(|erro| match erro {
            crate::ErroSql::Semantica(m) if m.contains("não existe") => crate::ErroSql::Semantica(format!(
                "{m} (na subconsulta; subconsulta que usa coluna da consulta de fora ainda não é suportada)"
            )),
            outro => outro,
        })
    };
    let uma_coluna = |saida: &Saida| -> Resultado<()> {
        if saida.colunas.len() == 1 {
            Ok(())
        } else {
            semantica(format!(
                "a subconsulta precisa devolver 1 coluna (devolveu {})",
                saida.colunas.len()
            ))
        }
    };
    match e {
        Expr::SubEscalar(s) => {
            let saida = rodar(s)?;
            uma_coluna(&saida)?;
            if saida.linhas.len() > 1 {
                return semantica(
                    "a subconsulta devolveu mais de uma linha (use IN, LIMIT 1 ou um agregado)",
                );
            }
            *e = Expr::Valor(
                saida
                    .linhas
                    .into_iter()
                    .next()
                    .map_or(Valor::Nulo, |mut l| l.remove(0)),
            );
        }
        Expr::SubExiste(s, negado) => {
            let mut s1 = (**s).clone();
            if s1.limite.is_none() {
                s1.limite = Some(Expr::Valor(Valor::Inteiro(1)));
            }
            let existe = !rodar(&s1)?.linhas.is_empty();
            *e = Expr::Valor(Valor::Booleano(existe != *negado));
        }
        Expr::SubEm(a, s, negado) => {
            resolver_expr(p, a, params)?;
            let saida = rodar(s)?;
            uma_coluna(&saida)?;
            let lista = saida
                .linhas
                .into_iter()
                .map(|mut l| Expr::Valor(l.remove(0)))
                .collect();
            let a = std::mem::replace(&mut **a, Expr::Valor(Valor::Nulo));
            *e = Expr::Em(Box::new(a), lista, *negado);
        }
        outro => {
            for f in crate::parser::filhos_mut(outro) {
                resolver_expr(p, f, params)?;
            }
        }
    }
    Ok(())
}

fn selecionar_simples<P: Paginas + ?Sized>(
    p: &P,
    s: &Selecao,
    params: &[Valor],
) -> Resultado<(Saida, String)> {
    // GROUP BY <número> = posição no SELECT (como SQLite e PostgreSQL): troca pela expressão.
    if s.agrupar
        .iter()
        .any(|g| matches!(g, Expr::Valor(Valor::Inteiro(_))))
    {
        let mut s2 = s.clone();
        for g in s2.agrupar.iter_mut() {
            if let Expr::Valor(Valor::Inteiro(n)) = g {
                let n = *n;
                if s.itens.iter().any(|i| matches!(i, Item::Tudo)) {
                    return semantica(format!("GROUP BY {n} não combina com SELECT *"));
                }
                let Some(Item::Expr(e, _)) =
                    usize::try_from(n - 1).ok().and_then(|i| s.itens.get(i))
                else {
                    return semantica(format!(
                        "GROUP BY {n}: o SELECT tem {} coluna(s); use de 1 a {}",
                        s.itens.len(),
                        s.itens.len()
                    ));
                };
                if tem_agregado(e) {
                    return semantica(format!("GROUP BY {n} aponta para um agregado"));
                }
                *g = e.clone();
            }
        }
        return selecionar_simples(p, &s2, params);
    }
    let agregado = !s.agrupar.is_empty()
        || s.tendo.is_some()
        || s.itens
            .iter()
            .any(|i| matches!(i, Item::Expr(e, _) if tem_agregado(e)));
    let limite = inteiro_constante(&s.limite, params, "LIMIT")?;
    let deslocamento = inteiro_constante(&s.deslocamento, params, "OFFSET")?.unwrap_or(0);
    let (nomes, mut tabela) = nomes_da_fonte(p, s)?;

    let mut colunas = Vec::new();
    let mut exprs: Vec<Expr> = Vec::new();
    for e in s.itens.iter().filter_map(|i| match i {
        Item::Expr(e, _) => Some(e),
        Item::Tudo => None,
    }) {
        conferir_colunas(e, &nomes, &[])?;
    }
    for e in s.agrupar.iter().chain(&s.tendo) {
        conferir_colunas(e, &nomes, &[])?;
    }
    for (i, item) in s.itens.iter().enumerate() {
        match item {
            Item::Tudo => {
                if agregado {
                    return semantica("SELECT * não combina com GROUP BY ou agregados");
                }
                for n in &nomes {
                    colunas.push(n.clone());
                    exprs.push(Expr::Coluna(n.clone()));
                }
            }
            Item::Expr(e, apelido) => {
                colunas.push(nome_saida(e, apelido, i));
                exprs.push(e.clone());
            }
        }
    }
    for (e, _) in &s.ordem {
        conferir_colunas(e, &nomes, &colunas)?;
        // ORDER BY <número> = posição no resultado: conferida antes de ler qualquer linha
        // (senão, com resultado vazio, o erro nunca apareceria).
        let posicao = match e {
            Expr::Valor(Valor::Inteiro(n)) => Some(*n),
            Expr::Negativo(x) if matches!(**x, Expr::Valor(Valor::Inteiro(_))) => Some(-1),
            _ => None,
        };
        if let Some(n) = posicao {
            if n < 1 || n as usize > colunas.len() {
                return semantica(format!(
                    "ORDER BY {n}: o resultado tem {} coluna(s); use de 1 a {}",
                    colunas.len(),
                    colunas.len()
                ));
            }
        }
    }
    let chave_ordem = |saida: &[Valor],
                       e: &Expr,
                       linha: &dyn Fn(&Expr) -> Resultado<Valor>|
     -> Resultado<Valor> {
        if let Expr::Valor(Valor::Inteiro(n)) = e {
            return saida
                .get((*n as usize).wrapping_sub(1))
                .cloned()
                .ok_or_else(|| {
                    crate::ErroSql::Semantica(format!(
                        "ORDER BY {n}: não existe a coluna {n} no resultado"
                    ))
                });
        }
        if let Expr::Coluna(c) = e {
            if let Some(i) = colunas.iter().position(|x| x == c) {
                if resolver_coluna(&nomes, c).is_err() || agregado {
                    return Ok(saida[i].clone());
                }
            }
        }
        linha(e)
    };
    let orc = Orcamento::novo();
    let fim = limite.map(|l| l.saturating_add(deslocamento) as usize);
    // Cada registro: (valores de saída, chaves de ordenação).
    let mut registros: Vec<(Vec<Valor>, Vec<Valor>)> = Vec::new();
    let plano;
    if agregado {
        // Cada grupo guarda só a primeira linha e os acumuladores, nunca as linhas.
        let mut molde = Vec::new();
        for e in exprs
            .iter()
            .chain(&s.tendo)
            .chain(s.ordem.iter().map(|(e, _)| e))
        {
            coletar_agregados(e, &mut molde)?;
        }
        let novos = || molde.iter().map(Acumulador::novo).collect::<Vec<_>>();
        let por_grupo = tamanho_linha(&[]) + 96 * molde.len();
        let mut grupos: std::collections::BTreeMap<Vec<u8>, Grupo> = Default::default();
        if s.agrupar.is_empty() {
            grupos.insert(
                Vec::new(),
                Grupo {
                    primeira: None,
                    acumuladores: novos(),
                },
            );
        }
        plano = fonte(p, s, params, tabela.take(), &orc, &mut |l| {
            let ctx = Ctx {
                nomes: &nomes,
                linha: &l,
                params,
            };
            let chave = if s.agrupar.is_empty() {
                Vec::new()
            } else {
                let k: Vec<Valor> = s
                    .agrupar
                    .iter()
                    .map(|g| avaliar(g, &ctx))
                    .collect::<Resultado<_>>()?;
                codificar_chave(&k).unwrap_or_else(|_| format!("{k:?}").into_bytes())
            };
            let g = match grupos.entry(chave) {
                std::collections::btree_map::Entry::Occupied(o) => o.into_mut(),
                std::collections::btree_map::Entry::Vacant(v) => {
                    orc.somar(por_grupo + v.key().len() + tamanho_linha(&l))?;
                    v.insert(Grupo {
                        primeira: None,
                        acumuladores: novos(),
                    })
                }
            };
            for a in &mut g.acumuladores {
                a.somar(&ctx)?;
            }
            if g.primeira.is_none() {
                g.primeira = Some(l);
            }
            Ok(true)
        })?;
        let vazia = vec![Valor::Nulo; nomes.len()];
        for (_, g) in grupos {
            let primeira = g.primeira.unwrap_or_else(|| vazia.clone());
            let valores: Vec<Valor> = g
                .acumuladores
                .iter()
                .map(Acumulador::resultado)
                .collect::<Resultado<_>>()?;
            let ctx = Ctx {
                nomes: &nomes,
                linha: &primeira,
                params,
            };
            let valor = |e: &Expr| -> Resultado<Valor> {
                avaliar(&trocar_agregados(e, &molde, &valores), &ctx)
            };
            let saida: Vec<Valor> = exprs.iter().map(&valor).collect::<Resultado<_>>()?;
            if let Some(t) = &s.tendo {
                if valor(t)? != Valor::Booleano(true) {
                    continue;
                }
            }
            let ordem = s
                .ordem
                .iter()
                .map(|(e, _)| chave_ordem(&saida, e, &valor))
                .collect::<Resultado<_>>()?;
            orc.somar(tamanho_linha(&saida))?;
            registros.push((saida, ordem));
        }
    } else if s.ordem.is_empty() {
        // Sem ordenação: pula o OFFSET, guarda só o que vai para o resultado e para no LIMIT.
        let mut lidas = 0usize;
        plano = fonte(p, s, params, tabela.take(), &orc, &mut |l| {
            if fim.is_some_and(|f| lidas >= f) {
                return Ok(false);
            }
            let ctx = Ctx {
                nomes: &nomes,
                linha: &l,
                params,
            };
            let saida: Vec<Valor> = exprs
                .iter()
                .map(|e| avaliar(e, &ctx))
                .collect::<Resultado<_>>()?;
            lidas += 1;
            if lidas as u64 > deslocamento {
                orc.somar(tamanho_linha(&saida))?;
                registros.push((saida, Vec::new()));
            }
            Ok(fim.is_none_or(|f| lidas < f))
        })?;
        return Ok((
            Saida {
                colunas,
                linhas: registros.into_iter().map(|(s, _)| s).collect(),
                afetadas: 0,
                ultimo_id: None,
            },
            plano,
        ));
    } else {
        // ORDER BY. Com LIMIT: um heap com as `OFFSET + LIMIT` melhores; a chave de ordenação
        // vem antes, e a linha que não entra é descartada sem montar a saída. Sem LIMIT: o
        // resultado inteiro conta no orçamento.
        let usa_saida = s.ordem.iter().any(|(e, _)| match e {
            Expr::Valor(Valor::Inteiro(_)) => true,
            Expr::Coluna(c) => {
                colunas.iter().any(|x| x == c) && resolver_coluna(&nomes, c).is_err()
            }
            _ => false,
        });
        let mut heap: std::collections::BinaryHeap<Registro<'_>> = Default::default();
        let mut seq = 0u64;
        plano = fonte(p, s, params, tabela.take(), &orc, &mut |l| {
            let ctx = Ctx {
                nomes: &nomes,
                linha: &l,
                params,
            };
            let valor = |e: &Expr| avaliar(e, &ctx);
            let monta_saida = || exprs.iter().map(valor).collect::<Resultado<Vec<Valor>>>();
            let mut saida = if usa_saida {
                Some(monta_saida()?)
            } else {
                None
            };
            let chave: Vec<Valor> = s
                .ordem
                .iter()
                .map(|(e, _)| chave_ordem(saida.as_deref().unwrap_or_default(), e, &valor))
                .collect::<Resultado<_>>()?;
            seq += 1;
            let Some(k) = fim else {
                let saida = match saida.take() {
                    Some(x) => x,
                    None => monta_saida()?,
                };
                orc.somar(tamanho_linha(&saida) + tamanho_linha(&chave))?;
                registros.push((saida, chave));
                return Ok(true);
            };
            if k == 0 {
                return Ok(true);
            }
            if heap.len() >= k {
                let pior = heap.peek().expect("heap cheio");
                if comparar_chaves(&chave, seq, &pior.chave, pior.seq, &s.ordem)
                    != std::cmp::Ordering::Less
                {
                    return Ok(true);
                }
            }
            let saida = match saida.take() {
                Some(x) => x,
                None => monta_saida()?,
            };
            orc.somar(tamanho_linha(&saida) + tamanho_linha(&chave))?;
            heap.push(Registro {
                chave,
                seq,
                saida,
                ordem: &s.ordem,
            });
            if heap.len() > k {
                if let Some(r) = heap.pop() {
                    orc.tirar(tamanho_linha(&r.saida) + tamanho_linha(&r.chave));
                }
            }
            Ok(true)
        })?;
        if fim.is_some() {
            registros = heap
                .into_sorted_vec()
                .into_iter()
                .map(|r| (r.saida, r.chave))
                .collect();
        }
    }
    if !s.ordem.is_empty() {
        ordenar(&mut registros, &s.ordem);
    }
    let linhas: Vec<Vec<Valor>> = registros
        .into_iter()
        .skip(deslocamento as usize)
        .take(limite.map_or(usize::MAX, |l| l as usize))
        .map(|(s, _)| s)
        .collect();
    Ok((
        Saida {
            colunas,
            linhas,
            afetadas: 0,
            ultimo_id: None,
        },
        plano,
    ))
}

/// Coluna do catálogo a partir da definição do SQL (avalia o DEFAULT).
fn coluna_de(c: &ColDef, params: &[Valor]) -> Resultado<Coluna> {
    let mut col = Coluna {
        nome: c.nome.clone(),
        tipo: c.tipo,
        nao_nulo: c.nao_nulo,
        padrao: Padrao::Nenhum,
    };
    col.padrao = match &c.padrao {
        None => Padrao::Nenhum,
        Some(Expr::Funcao(f, args, _)) if args.is_empty() && (f == "agora" || f == "now") => {
            Padrao::Agora
        }
        Some(e) => match constante(e, params) {
            Some(v) => Padrao::Valor(coagir(v, &col)?),
            None => {
                return semantica(format!(
                    "o DEFAULT da coluna \"{}\" precisa ser um valor fixo ou AGORA()",
                    c.nome
                ));
            }
        },
    };
    Ok(col)
}

fn coagir(v: Valor, c: &Coluna) -> Resultado<Valor> {
    match (v, c.tipo) {
        (Valor::Nulo, _) => Ok(Valor::Nulo),
        (Valor::Inteiro(i), Tipo::Real) => Ok(Valor::Real(i as f64)),
        (Valor::Decimal(d), Tipo::Real) => Ok(Valor::Real(d.para_real())),
        (v @ (Valor::Inteiro(_) | Valor::Real(_)), Tipo::Decimal) => match decimal_de(&v) {
            Some(d) => Ok(Valor::Decimal(d)),
            None => semantica(format!(
                "valor fora do limite do DECIMAL na coluna \"{}\"",
                c.nome
            )),
        },
        // Texto para decimal ou data: útil para quem manda JSON e quer o valor exato.
        (Valor::Texto(t), Tipo::Decimal) => match Decimal::de_texto(&t) {
            Some(d) => Ok(Valor::Decimal(d)),
            None => semantica(format!(
                "\"{t}\" não é um número decimal (coluna \"{}\")",
                c.nome
            )),
        },
        (Valor::Texto(t), Tipo::DataHora) => match datahora::de_texto(&t) {
            Some(d) => Ok(Valor::DataHora(d)),
            None => semantica(format!(
                "\"{t}\" não é uma data (coluna \"{}\"; use AAAA-MM-DD ou AAAA-MM-DD HH:MM:SS)",
                c.nome
            )),
        },
        (v, t) if v.tipo() == Some(t) => Ok(v),
        (v, t) => semantica(format!(
            "a coluna \"{}\" é {} e recebeu {}",
            c.nome,
            t.nome(),
            v.tipo().map_or("NULL", |x| x.nome())
        )),
    }
}

/// Chaves primárias das linhas que passam no WHERE (só as chaves ficam na memória; cada
/// linha é relida na hora de alterar).
fn chaves_que_casam<P: Paginas + ?Sized>(
    p: &P,
    t: &Tabela,
    onde: Option<&Expr>,
    params: &[Valor],
) -> Resultado<Vec<Vec<Valor>>> {
    let nomes: Vec<String> = t.def().colunas.iter().map(|c| c.nome.clone()).collect();
    if let Some(o) = onde {
        conferir_colunas(o, &nomes, &[])?;
    }
    let acesso = planejar(t, onde, params, u64::MAX);
    let orc = Orcamento::novo();
    let mut v = Vec::new();
    // Só precisa da chave e das colunas do WHERE (o índice pode bastar).
    let mut usadas: Vec<usize> = t.def().chave.clone();
    let usadas = match onde {
        Some(o) => colunas_da_expr(o, &nomes, &mut usadas).map(|_| usadas),
        None => Some(usadas),
    };
    percorrer(p, t, &acesso, u64::MAX, usadas.as_deref(), &mut |l| {
        let passou = onde.map_or(Ok(true), |o| {
            passa(
                o,
                &Ctx {
                    nomes: &nomes,
                    linha: &l,
                    params,
                },
            )
        })?;
        if passou {
            let k = t.chave_de(&l);
            orc.somar(tamanho_linha(&k))?;
            v.push(k);
        }
        Ok(true)
    })?;
    Ok(v)
}

fn sistema(nome: &str) -> Resultado<()> {
    if nome.starts_with(catalogo::PREFIXO_SISTEMA) {
        return semantica(format!("\"{nome}\" é uma tabela do sistema (só leitura)"));
    }
    Ok(())
}

pub(crate) fn executar_comando<P: PaginasMut + ?Sized>(
    tx: &mut P,
    c: &Comando,
    params: &[Valor],
) -> Resultado<Saida> {
    if let Some(resolvido) = resolver_subconsultas(tx, c, params)? {
        return executar_comando(tx, &resolvido, params);
    }
    let afetadas = |n: u64| Saida {
        colunas: Vec::new(),
        linhas: Vec::new(),
        afetadas: n,
        ultimo_id: None,
    };
    match c {
        Comando::Verificar { .. } => semantica(
            "VERIFY confere uma foto do banco: mande-o sozinho (ou só com SELECTs), sem comandos que gravam",
        ),
        Comando::Selecionar(s) => Ok(selecionar(tx, s, params)?.0),
        Comando::Explicar(s) => {
            let (_, plano) = selecionar(tx, s, params)?;
            Ok(Saida {
                colunas: vec!["plano".into()],
                linhas: vec![vec![Valor::Texto(plano)]],
                afetadas: 0,
                ultimo_id: None,
            })
        }
        Comando::CriarTabela {
            nome,
            se_nao_existe,
            colunas,
            chave,
        } => {
            if *se_nao_existe && catalogo::tabela(tx, nome)?.is_some() {
                return Ok(afetadas(0));
            }
            let cols: Vec<Coluna> = colunas
                .iter()
                .map(|c| coluna_de(c, params))
                .collect::<Resultado<_>>()?;
            let autos: Vec<&str> = colunas
                .iter()
                .filter(|c| c.auto)
                .map(|c| c.nome.as_str())
                .collect();
            if autos.len() > 1 {
                return semantica("só uma coluna pode ser de numeração automática");
            }
            let chave: Vec<&str> = chave.iter().map(String::as_str).collect();
            catalogo::criar_tabela_com(tx, nome, &cols, &chave, autos.first().copied())?;
            Ok(afetadas(0))
        }
        Comando::AdicionarColuna { tabela, coluna } => {
            sistema(tabela)?;
            catalogo::adicionar_coluna(tx, tabela, &coluna_de(coluna, params)?)?;
            Ok(afetadas(0))
        }
        Comando::RenomearTabela { de, para } => {
            sistema(de)?;
            catalogo::renomear_tabela(tx, de, para)?;
            Ok(afetadas(0))
        }
        Comando::RenomearColuna { tabela, de, para } => {
            sistema(tabela)?;
            catalogo::renomear_coluna(tx, tabela, de, para)?;
            Ok(afetadas(0))
        }
        Comando::ApagarTabela { nome, se_existe } => {
            match catalogo::remover_tabela(tx, nome) {
                Err(ErroCatalogo::TabelaNaoExiste(_)) if *se_existe => {}
                r => r?,
            }
            Ok(afetadas(0))
        }
        Comando::CriarIndice {
            nome,
            tabela,
            colunas,
            unico,
            se_nao_existe,
        } => {
            sistema(tabela)?;
            let cols: Vec<&str> = colunas.iter().map(String::as_str).collect();
            match catalogo::criar_indice(tx, nome, tabela, &cols, *unico) {
                Err(ErroCatalogo::IndiceJaExiste(_)) if *se_nao_existe => {}
                r => r?,
            }
            Ok(afetadas(0))
        }
        Comando::ApagarIndice { nome, se_existe } => {
            match catalogo::remover_indice(tx, nome) {
                Err(ErroCatalogo::IndiceNaoExiste(_)) if *se_existe => {}
                r => r?,
            }
            Ok(afetadas(0))
        }
        Comando::Inserir {
            tabela,
            colunas,
            linhas,
            conflito,
            retornando,
        } => {
            sistema(tabela)?;
            let t = catalogo::tabela_obrigatoria(tx, tabela)?;
            let d = t.def();
            let nomes: Vec<String> = d.colunas.iter().map(|c| c.nome.clone()).collect();
            let colunas_ret = match retornando {
                Some(itens) => preparar_retorno(itens, &nomes)?,
                None => Vec::new(),
            };
            let mut devolvidas: Vec<Vec<Valor>> = Vec::new();
            // Upsert: SET pode usar a coluna atual (`col`, `tabela.col`) e a que ia entrar
            // (`excluded.col`).
            let nomes_upsert: Vec<String> = nomes
                .iter()
                .cloned()
                .chain(nomes.iter().map(|n| format!("excluded.{n}")))
                .collect();
            let alvos_upsert: Vec<(usize, &Expr)> = match conflito {
                Conflito::Atualizar { mudancas, onde } => {
                    for e in mudancas.iter().map(|(_, e)| e).chain(onde) {
                        conferir_colunas(e, &nomes_upsert, &[])?;
                    }
                    mudancas
                        .iter()
                        .map(|(c, e)| {
                            nomes
                                .iter()
                                .position(|x| x == c)
                                .map(|i| (i, e))
                                .ok_or_else(|| {
                                    crate::ErroSql::Semantica(format!(
                                        "a tabela não tem a coluna \"{c}\""
                                    ))
                                })
                        })
                        .collect::<Resultado<_>>()?
                }
                _ => Vec::new(),
            };
            let posicoes: Vec<usize> = match colunas {
                None => (0..d.colunas.len()).collect(),
                Some(cs) => cs
                    .iter()
                    .map(|c| {
                        d.colunas.iter().position(|x| &x.nome == c).ok_or_else(|| {
                            crate::ErroSql::Semantica(format!("a tabela não tem a coluna \"{c}\""))
                        })
                    })
                    .collect::<Resultado<_>>()?,
            };
            let mut n = 0;
            let mut ultimo_id = None;
            for exprs in linhas {
                if exprs.len() != posicoes.len() {
                    return semantica(format!(
                        "{} coluna(s) e {} valor(es)",
                        posicoes.len(),
                        exprs.len()
                    ));
                }
                let mut parcial: Vec<Option<Valor>> = vec![None; d.colunas.len()];
                for (e, &pos) in exprs.iter().zip(&posicoes) {
                    let v = avaliar(
                        e,
                        &Ctx {
                            nomes: &[],
                            linha: &[],
                            params,
                        },
                    )?;
                    parcial[pos] = Some(coagir(v, &d.colunas[pos])?);
                }
                let linha = t.preencher(tx, parcial)?;
                if let Some(Valor::Inteiro(id)) = d.auto.map(|a| &linha[a]) {
                    ultimo_id = Some(*id);
                }
                let gravada: Option<Vec<Valor>> = match conflito {
                    Conflito::Erro => {
                        t.inserir(tx, &linha)?;
                        Some(linha)
                    }
                    Conflito::Substituir => {
                        t.gravar(tx, &linha)?;
                        Some(linha)
                    }
                    Conflito::Ignorar => match t.inserir(tx, &linha) {
                        Ok(()) => Some(linha),
                        Err(ErroCatalogo::ChaveDuplicada) => None,
                        Err(e) => return Err(e.into()),
                    },
                    Conflito::Atualizar { onde, .. } => match t.inserir(tx, &linha) {
                        Ok(()) => Some(linha),
                        Err(ErroCatalogo::ChaveDuplicada) => {
                            let chave = t.chave_de(&linha);
                            let Some(antiga) = t.obter(tx, &chave)? else {
                                return semantica(
                                    "conflito sem linha na chave primária (erro interno)",
                                );
                            };
                            let junta: Vec<Valor> = antiga.iter().chain(&linha).cloned().collect();
                            let ctx = Ctx {
                                nomes: &nomes_upsert,
                                linha: &junta,
                                params,
                            };
                            let vale = match onde {
                                Some(o) => passa(o, &ctx)?,
                                None => true,
                            };
                            if vale {
                                let mut nova = antiga.clone();
                                for (i, e) in &alvos_upsert {
                                    nova[*i] = coagir(avaliar(e, &ctx)?, &d.colunas[*i])?;
                                }
                                if t.chave_de(&nova) != chave {
                                    t.remover(tx, &chave)?;
                                    t.inserir(tx, &nova)?;
                                } else {
                                    t.gravar(tx, &nova)?;
                                }
                                Some(nova)
                            } else {
                                None
                            }
                        }
                        Err(e) => return Err(e.into()),
                    },
                };
                if let Some(g) = gravada {
                    n += 1;
                    if let Some(itens) = retornando {
                        devolvidas.push(linha_de_retorno(itens, &nomes, &g, params)?);
                    }
                }
            }
            Ok(Saida {
                ultimo_id,
                colunas: colunas_ret,
                linhas: devolvidas,
                ..afetadas(n)
            })
        }
        Comando::Atualizar {
            tabela,
            mudancas,
            onde,
            retornando,
        } => {
            sistema(tabela)?;
            let t = catalogo::tabela_obrigatoria(tx, tabela)?;
            let d = t.def();
            let nomes: Vec<String> = d.colunas.iter().map(|c| c.nome.clone()).collect();
            let alvos: Vec<(usize, &Expr)> = mudancas
                .iter()
                .map(|(c, e)| {
                    nomes
                        .iter()
                        .position(|x| x == c)
                        .map(|i| (i, e))
                        .ok_or_else(|| {
                            crate::ErroSql::Semantica(format!("a tabela não tem a coluna \"{c}\""))
                        })
                })
                .collect::<Resultado<_>>()?;
            for (_, e) in &alvos {
                conferir_colunas(e, &nomes, &[])?;
            }
            let colunas_ret = match retornando {
                Some(itens) => preparar_retorno(itens, &nomes)?,
                None => Vec::new(),
            };
            let mut devolvidas: Vec<Vec<Valor>> = Vec::new();
            let chaves = chaves_que_casam(tx, &t, onde.as_ref(), params)?;
            let mut n = 0u64;
            for chave in &chaves {
                let Some(antiga) = t.obter_por_bytes(tx, &codificar_chave(chave)?, u64::MAX)?
                else {
                    continue;
                };
                let antiga = &antiga;
                n += 1;
                let mut nova = antiga.clone();
                for (i, e) in &alvos {
                    let v = avaliar(
                        e,
                        &Ctx {
                            nomes: &nomes,
                            linha: antiga,
                            params,
                        },
                    )?;
                    nova[*i] = coagir(v, &d.colunas[*i])?;
                }
                if t.chave_de(&nova) != t.chave_de(antiga) {
                    t.remover(tx, &t.chave_de(antiga))?;
                    t.inserir(tx, &nova)?;
                } else {
                    t.gravar(tx, &nova)?;
                }
                if let Some(itens) = retornando {
                    devolvidas.push(linha_de_retorno(itens, &nomes, &nova, params)?);
                }
            }
            Ok(Saida {
                colunas: colunas_ret,
                linhas: devolvidas,
                ..afetadas(n)
            })
        }
        Comando::Remover {
            tabela,
            onde,
            retornando,
        } => {
            sistema(tabela)?;
            let t = catalogo::tabela_obrigatoria(tx, tabela)?;
            let nomes: Vec<String> = t.def().colunas.iter().map(|c| c.nome.clone()).collect();
            let colunas_ret = match retornando {
                Some(itens) => preparar_retorno(itens, &nomes)?,
                None => Vec::new(),
            };
            let mut devolvidas: Vec<Vec<Valor>> = Vec::new();
            let chaves = chaves_que_casam(tx, &t, onde.as_ref(), params)?;
            let mut n = 0u64;
            for chave in &chaves {
                // Com RETURNING, lê a linha antes de remover (devolve como estava).
                let antes = match retornando {
                    Some(_) => t.obter(tx, chave)?,
                    None => None,
                };
                let removeu = t.remover(tx, chave)?;
                n += u64::from(removeu);
                if let (true, Some(itens), Some(l)) = (removeu, retornando, antes) {
                    devolvidas.push(linha_de_retorno(itens, &nomes, &l, params)?);
                }
            }
            Ok(Saida {
                colunas: colunas_ret,
                linhas: devolvidas,
                ..afetadas(n)
            })
        }
    }
}

/// Executa um SELECT (ou EXPLAIN) numa leitura.
pub(crate) fn consultar_comando<P: Paginas + ?Sized>(
    p: &P,
    c: &Comando,
    params: &[Valor],
) -> Resultado<Saida> {
    if let Some(resolvido) = resolver_subconsultas(p, c, params)? {
        return consultar_comando(p, &resolvido, params);
    }
    match c {
        Comando::Selecionar(s) => Ok(selecionar(p, s, params)?.0),
        Comando::Explicar(s) => {
            let (_, plano) = selecionar(p, s, params)?;
            Ok(Saida {
                colunas: vec!["plano".into()],
                linhas: vec![vec![Valor::Texto(plano)]],
                afetadas: 0,
                ultimo_id: None,
            })
        }
        Comando::Verificar { ancora } => verificar(p, ancora.as_deref()),
        _ => semantica("só SELECT numa leitura; para gravar use uma transação"),
    }
}

/// Comandos já analisados, pelo texto do SQL (o mesmo texto com parâmetros `?` diferentes
/// não é analisado de novo, como um comando preparado). Limitado: quando enche, esvazia.
static ANALISADOS: std::sync::Mutex<
    Option<std::collections::HashMap<String, std::sync::Arc<Vec<Comando>>>>,
> = std::sync::Mutex::new(None);
const ANALISADOS_MAX: usize = 1024;

pub(crate) fn comandos(sql: &str) -> Resultado<std::sync::Arc<Vec<Comando>>> {
    {
        let g = ANALISADOS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = g.as_ref().and_then(|m| m.get(sql)) {
            return Ok(std::sync::Arc::clone(c));
        }
    }
    let c = std::sync::Arc::new(analisar(sql)?);
    let mut g = ANALISADOS.lock().unwrap_or_else(|e| e.into_inner());
    let m = g.get_or_insert_with(Default::default);
    if m.len() >= ANALISADOS_MAX {
        m.clear();
    }
    m.insert(sql.to_string(), std::sync::Arc::clone(&c));
    Ok(c)
}

/// `VERIFY`: uma linha por item (`item`, `valor`); cada problema vira uma linha `problema`.
fn verificar<P: Paginas + ?Sized>(p: &P, ancora: Option<&str>) -> Resultado<Saida> {
    let ancora = match ancora {
        Some(t) => Some(
            t.parse::<siouxdb_transacoes::Ancora>()
                .map_err(ErroSql::Semantica)?,
        ),
        None => None,
    };
    let r = siouxdb_transacoes::razao::verificar(p, ancora.as_ref());
    let txt = |a: &str, b: String| vec![Valor::Texto(a.into()), Valor::Texto(b)];
    let num = |a: &str, n: u64| vec![Valor::Texto(a.into()), Valor::Inteiro(n as i64)];
    let mut linhas = vec![
        txt("resultado", if r.ok() { "OK" } else { "FALHOU" }.into()),
        num("confirmacoes", r.confirmacoes),
        num("primeiro_lsn", r.primeiro_lsn),
        num("ultimo_lsn", r.ultimo_lsn),
        num("paginas", r.paginas),
    ];
    if r.ultimo_instante > 0 {
        linhas.push(vec![
            Valor::Texto("ultimo_instante".into()),
            Valor::DataHora(r.ultimo_instante as i64),
        ]);
    }
    if let Some(a) = r.ancora {
        linhas.push(txt("ancora", a.to_string()));
    }
    for m in r.problemas {
        linhas.push(txt("problema", m));
    }
    Ok(Saida {
        colunas: vec!["item".into(), "valor".into()],
        linhas,
        afetadas: 0,
        ultimo_id: None,
    })
}
