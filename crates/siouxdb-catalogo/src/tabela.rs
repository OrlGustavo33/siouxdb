//! Tabela versionada: log quente + índice da chave primária.
//!
//! O índice (árvore B+) leva da chave primária à **versão mais nova** da linha no log. Uma
//! remoção também é uma versão; a chave continua no índice, apontando para a marca de
//! remoção, para o histórico continuar alcançável.

use crate::log::{self, Pontas, Ponteiro};
use crate::valor::{
    Tipo, Valor, codificar_chave, codificar_linha, decodificar_chave, decodificar_linha,
    decodificar_linha_parcial,
};
use crate::{ErroCatalogo, Resultado};
use siouxdb_armazenamento::{NumeroPagina, TipoPagina};
use siouxdb_indices::arvore::{self, Cursor, ResumoArvore};
use siouxdb_transacoes::{Paginas, PaginasMut};
use std::time::{SystemTime, UNIX_EPOCH};

/// Valor que a coluna recebe quando a gravação não informa um.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Padrao {
    /// Nenhum (fica nulo).
    #[default]
    Nenhum,
    /// Um valor fixo.
    Valor(Valor),
    /// A data e hora do momento da gravação.
    Agora,
}

/// Uma coluna.
#[derive(Debug, Clone, PartialEq)]
pub struct Coluna {
    /// Nome (minúsculas, sem acento).
    pub nome: String,
    /// Tipo.
    pub tipo: Tipo,
    /// Recusa nulo? (Colunas da chave primária sempre recusam.)
    pub nao_nulo: bool,
    /// Valor padrão.
    pub padrao: Padrao,
}

impl Coluna {
    /// Coluna que aceita nulo.
    pub fn nova(nome: &str, tipo: Tipo) -> Coluna {
        Coluna {
            nome: nome.to_string(),
            tipo,
            nao_nulo: false,
            padrao: Padrao::Nenhum,
        }
    }

    /// Coluna que recusa nulo.
    pub fn obrigatoria(nome: &str, tipo: Tipo) -> Coluna {
        Coluna {
            nome: nome.to_string(),
            tipo,
            nao_nulo: true,
            padrao: Padrao::Nenhum,
        }
    }

    /// A mesma coluna com um valor padrão.
    pub fn com_padrao(mut self, padrao: Padrao) -> Coluna {
        self.padrao = padrao;
        self
    }
}

/// Definição de uma tabela, como está no catálogo.
#[derive(Debug, Clone, PartialEq)]
pub struct DefTabela {
    /// Identificador (nunca reaproveitado).
    pub id: u64,
    /// Nome.
    pub nome: String,
    /// Colunas, na ordem.
    pub colunas: Vec<Coluna>,
    /// Posições das colunas da chave primária, na ordem da chave.
    pub chave: Vec<usize>,
    /// Página de cabeçalho da tabela.
    pub cabecalho: NumeroPagina,
    /// Índices secundários.
    pub indices: Vec<DefIndice>,
    /// Coluna de numeração automática (inteira), se houver.
    pub auto: Option<usize>,
}

/// Um índice secundário: leva dos valores de algumas colunas à chave primária. Guarda o
/// estado **atual** (não é versionado); leituras "como estava" usam a tabela.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefIndice {
    /// Nome (único no banco).
    pub nome: String,
    /// Posições das colunas indexadas, na ordem.
    pub colunas: Vec<usize>,
    /// Recusa dois valores iguais (nulos não contam, como no SQL).
    pub unico: bool,
    /// Raiz da árvore do índice.
    pub raiz: NumeroPagina,
}

/// Uma versão de uma linha, no histórico.
#[derive(Debug, Clone, PartialEq)]
pub struct VersaoLinha {
    /// LSN da transação que gravou.
    pub lsn: u64,
    /// Instante da gravação (µs desde 1970).
    pub instante: u64,
    /// A linha, ou `None` se esta versão é uma remoção.
    pub linha: Option<Vec<Valor>>,
}

/// O que uma compactação fez.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResumoCompactacao {
    /// Versões no log antes.
    pub versoes_antes: u64,
    /// Versões no log depois.
    pub versoes_depois: u64,
    /// Chaves removidas que saíram de vez do índice.
    pub chaves_apagadas: u64,
}

/// Contagens de uma tabela.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Contagem {
    /// Linhas que existem agora.
    pub linhas: u64,
    /// Versões no log (toda gravação e remoção conta).
    pub versoes: u64,
}

/// Dados guardados na página de cabeçalho da tabela.
#[derive(Debug, Clone, Copy, Default)]
struct Cab {
    raiz: NumeroPagina,
    pontas: Pontas,
    versoes: u64,
    linhas: u64,
    /// Maior número já usado na coluna de numeração automática.
    ultimo_auto: i64,
}

const RUIM: ErroCatalogo = ErroCatalogo::Corrompido("cabeçalho de tabela com forma inesperada");

impl Cab {
    fn ler<P: Paginas + ?Sized>(p: &P, numero: NumeroPagina) -> Resultado<Cab> {
        let pagina = p.pagina(numero)?;
        if pagina.tipo() != TipoPagina::CabecalhoTabela {
            return Err(RUIM);
        }
        let b = pagina.conteudo();
        let v = |i: usize| u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().expect("8"));
        Ok(Cab {
            raiz: v(0),
            pontas: Pontas {
                primeira: v(1),
                cauda: v(2),
            },
            versoes: v(3),
            linhas: v(4),
            ultimo_auto: v(5) as i64,
        })
    }

    fn gravar<P: PaginasMut + ?Sized>(&self, tx: &mut P, numero: NumeroPagina) -> Resultado<()> {
        let b = tx.pagina_mut(numero)?.conteudo_mut();
        for (i, v) in [
            self.raiz,
            self.pontas.primeira,
            self.pontas.cauda,
            self.versoes,
            self.linhas,
            self.ultimo_auto as u64,
        ]
        .into_iter()
        .enumerate()
        {
            b[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
        }
        Ok(())
    }
}

fn agora() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

enum Modo {
    Inserir,
    Gravar,
    Remover,
}

/// Uma tabela aberta.
#[derive(Debug, Clone, PartialEq)]
pub struct Tabela {
    def: DefTabela,
}

impl Tabela {
    pub(crate) fn nova(def: DefTabela) -> Tabela {
        Tabela { def }
    }

    /// Cria as páginas de uma tabela nova (cabeçalho e raiz do índice) e devolve o cabeçalho.
    pub(crate) fn criar_paginas<P: PaginasMut + ?Sized>(tx: &mut P) -> Resultado<NumeroPagina> {
        let cabecalho = tx.alocar(TipoPagina::CabecalhoTabela)?;
        let raiz = arvore::criar(tx)?;
        Cab {
            raiz,
            ..Cab::default()
        }
        .gravar(tx, cabecalho)?;
        Ok(cabecalho)
    }

    /// Libera todas as páginas da tabela.
    pub(crate) fn liberar_paginas<P: PaginasMut + ?Sized>(&self, tx: &mut P) -> Resultado<()> {
        let cab = Cab::ler(tx, self.def.cabecalho)?;
        arvore::liberar(tx, cab.raiz)?;
        log::liberar(tx, cab.pontas.primeira)?;
        for i in &self.def.indices {
            arvore::liberar(tx, i.raiz)?;
        }
        tx.liberar(self.def.cabecalho)?;
        Ok(())
    }

    /// Definição da tabela.
    pub fn def(&self) -> &DefTabela {
        &self.def
    }

    fn invalida(&self, motivo: String) -> ErroCatalogo {
        ErroCatalogo::LinhaInvalida(format!("tabela \"{}\": {motivo}", self.def.nome))
    }

    fn validar(&self, linha: &[Valor]) -> Resultado<()> {
        if linha.len() != self.def.colunas.len() {
            return Err(self.invalida(format!(
                "esperava {} valores, vieram {}",
                self.def.colunas.len(),
                linha.len()
            )));
        }
        for (i, (v, c)) in linha.iter().zip(&self.def.colunas).enumerate() {
            match v.tipo() {
                None if c.nao_nulo || self.def.chave.contains(&i) => {
                    return Err(self.invalida(format!("a coluna \"{}\" não aceita nulo", c.nome)));
                }
                Some(t) if t != c.tipo => {
                    return Err(self.invalida(format!(
                        "a coluna \"{}\" é {} e recebeu {}",
                        c.nome,
                        c.tipo.nome(),
                        t.nome()
                    )));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Codifica a chave primária de uma linha completa.
    fn chave_da_linha(&self, linha: &[Valor]) -> Resultado<Vec<u8>> {
        let partes: Vec<Valor> = self.def.chave.iter().map(|&i| linha[i].clone()).collect();
        codificar_chave(&partes)
    }

    /// Codifica uma chave primária dada pelos valores das colunas da chave, na ordem.
    fn chave_dos_valores(&self, chave: &[Valor]) -> Resultado<Vec<u8>> {
        if chave.len() != self.def.chave.len() {
            return Err(self.invalida(format!(
                "a chave tem {} coluna(s), vieram {}",
                self.def.chave.len(),
                chave.len()
            )));
        }
        for (v, &i) in chave.iter().zip(&self.def.chave) {
            if v.tipo() != Some(self.def.colunas[i].tipo) {
                return Err(self.invalida(format!(
                    "valor de tipo errado para a coluna de chave \"{}\"",
                    self.def.colunas[i].nome
                )));
            }
        }
        codificar_chave(chave)
    }

    fn escrever<P: PaginasMut + ?Sized>(
        &self,
        tx: &mut P,
        chave: &[u8],
        linha: Option<&[Valor]>,
        modo: Modo,
    ) -> Resultado<bool> {
        let dados = linha.map(codificar_linha).unwrap_or_default();
        let mut cab = Cab::ler(tx, self.def.cabecalho)?;
        let anterior = match arvore::obter_com(tx, cab.raiz, chave, Ponteiro::de_bytes)? {
            Some(p) => p?,
            None => Ponteiro::NENHUM,
        };
        let existia = !anterior.nenhum() && !log::ler_com(tx, anterior, |v| v.removida)?;
        match modo {
            Modo::Inserir if existia => return Err(ErroCatalogo::ChaveDuplicada),
            Modo::Remover if !existia => return Ok(false),
            _ => {}
        }
        let removendo = matches!(modo, Modo::Remover);
        // Índices: a linha antiga sai, a nova entra. Único é conferido antes de gravar nada.
        let antiga = if existia && !self.def.indices.is_empty() {
            self.resolver(tx, anterior, u64::MAX)?
        } else {
            None
        };
        if let Some(nova) = linha {
            for idx in self.def.indices.iter().filter(|i| i.unico) {
                self.conferir_unico(tx, idx, nova, chave)?;
            }
        }
        for idx in &self.def.indices {
            if let Some(a) = &antiga {
                arvore::remover(tx, idx.raiz, &chave_indice(idx, a, chave)?)?;
            }
            if let Some(nova) = linha {
                arvore::inserir(tx, idx.raiz, &chave_indice(idx, nova, chave)?, chave)?;
            }
        }
        let dados = dados.as_slice();
        let ponteiro = log::anexar(
            tx,
            &mut cab.pontas,
            removendo,
            anterior,
            tx.lsn(),
            agora(),
            chave,
            dados,
        )?;
        arvore::inserir(tx, cab.raiz, chave, &ponteiro.bytes())?;
        cab.versoes = cab.versoes.saturating_add(1);
        if let (Some(i), Some(nova)) = (self.def.auto, linha) {
            if let Valor::Inteiro(v) = nova[i] {
                cab.ultimo_auto = cab.ultimo_auto.max(v);
            }
        }
        match (existia, removendo) {
            (false, false) => cab.linhas = cab.linhas.saturating_add(1),
            (true, true) => cab.linhas = cab.linhas.saturating_sub(1),
            _ => {}
        }
        cab.gravar(tx, self.def.cabecalho)?;
        Ok(existia)
    }

    /// Insere uma linha nova. Erro [`ErroCatalogo::ChaveDuplicada`] se a chave já existe.
    pub fn inserir<P: PaginasMut + ?Sized>(&self, tx: &mut P, linha: &[Valor]) -> Resultado<()> {
        self.validar(linha)?;
        let chave = self.chave_da_linha(linha)?;
        self.escrever(tx, &chave, Some(linha), Modo::Inserir)
            .map(|_| ())
    }

    /// Grava a linha, criando ou substituindo. Devolve `true` se já existia.
    pub fn gravar<P: PaginasMut + ?Sized>(&self, tx: &mut P, linha: &[Valor]) -> Resultado<bool> {
        self.validar(linha)?;
        let chave = self.chave_da_linha(linha)?;
        self.escrever(tx, &chave, Some(linha), Modo::Gravar)
    }

    /// Remove a linha com essa chave primária. Devolve `true` se existia.
    pub fn remover<P: PaginasMut + ?Sized>(&self, tx: &mut P, chave: &[Valor]) -> Resultado<bool> {
        let chave = self.chave_dos_valores(chave)?;
        self.escrever(tx, &chave, None, Modo::Remover)
    }

    fn conferir_unico<P: Paginas + ?Sized>(
        &self,
        p: &P,
        idx: &DefIndice,
        linha: &[Valor],
        chave: &[u8],
    ) -> Resultado<()> {
        let valores: Vec<Valor> = idx.colunas.iter().map(|&i| linha[i].clone()).collect();
        if valores.iter().any(|v| matches!(v, Valor::Nulo)) {
            return Ok(());
        }
        let prefixo = codificar_chave(&valores)?;
        let fim = fim_do_prefixo(&prefixo);
        let mut c = Cursor::novo(p, idx.raiz, Some(&prefixo), Some(&fim))?;
        while let Some(outra) = c.proximo_com(|_, v| v != chave)? {
            if outra {
                return Err(ErroCatalogo::UnicoViolado(idx.nome.clone()));
            }
        }
        Ok(())
    }

    /// Preenche um índice novo com as linhas atuais (usado ao criar índice em tabela com dados).
    pub(crate) fn preencher_indice<P: PaginasMut + ?Sized>(
        &self,
        tx: &mut P,
        idx: &DefIndice,
    ) -> Resultado<()> {
        let linhas = self.varrer(tx, None, None)?.todas()?;
        for linha in linhas {
            let chave = self.chave_da_linha(&linha)?;
            if idx.unico {
                self.conferir_unico(tx, idx, &linha, &chave)?;
            }
            arvore::inserir(tx, idx.raiz, &chave_indice(idx, &linha, &chave)?, &chave)?;
        }
        Ok(())
    }

    /// Chaves primárias (codificadas) cujas colunas do índice `posicao` estão entre `inicio`
    /// e `fim` (bytes de [`codificar_chave`], `fim` exclusivo). Estado atual.
    pub fn buscar_no_indice<P: Paginas + ?Sized>(
        &self,
        p: &P,
        posicao: usize,
        inicio: Option<&[u8]>,
        fim: Option<&[u8]>,
    ) -> Resultado<Vec<Vec<u8>>> {
        let idx = self
            .def
            .indices
            .get(posicao)
            .ok_or(ErroCatalogo::Corrompido("índice inexistente"))?;
        let mut c = Cursor::novo(p, idx.raiz, inicio, fim)?;
        let mut v = Vec::new();
        while let Some(pk) = c.proximo_com(|_, v| v.to_vec())? {
            v.push(pk);
        }
        Ok(v)
    }

    /// Percorre um índice **sem ir à tabela**: cada linha vem só com as colunas do índice e
    /// as da chave primária preenchidas (as demais ficam NULL). Vale para o estado atual
    /// (o índice não guarda histórico).
    pub fn varrer_indice<'p, P: Paginas + ?Sized>(
        &'p self,
        p: &'p P,
        posicao: usize,
        inicio: Option<&[u8]>,
        fim: Option<&[u8]>,
    ) -> Resultado<VarreduraIndice<'p, P>> {
        let idx = self
            .def
            .indices
            .get(posicao)
            .ok_or(ErroCatalogo::Corrompido("índice inexistente"))?;
        Ok(VarreduraIndice {
            tabela: self,
            colunas: &idx.colunas,
            cursor: Cursor::novo(p, idx.raiz, inicio, fim)?,
        })
    }

    /// Linha pela chave primária já codificada, como estava no LSN `lsn`.
    pub fn obter_por_bytes<P: Paginas + ?Sized>(
        &self,
        p: &P,
        chave: &[u8],
        lsn: u64,
    ) -> Resultado<Option<Vec<Valor>>> {
        let cab = Cab::ler(p, self.def.cabecalho)?;
        match arvore::obter_com(p, cab.raiz, chave, Ponteiro::de_bytes)? {
            Some(pt) => self.resolver(p, pt?, lsn),
            None => Ok(None),
        }
    }

    /// Como [`Tabela::obter_por_bytes`], montando só as colunas marcadas em `quer` (as
    /// outras vêm NULL).
    pub fn obter_por_bytes_parcial<P: Paginas + ?Sized>(
        &self,
        p: &P,
        chave: &[u8],
        lsn: u64,
        quer: Option<&[bool]>,
    ) -> Resultado<Option<Vec<Valor>>> {
        let cab = Cab::ler(p, self.def.cabecalho)?;
        match arvore::obter_com(p, cab.raiz, chave, Ponteiro::de_bytes)? {
            Some(pt) => self.resolver_parcial(p, pt?, lsn, quer),
            None => Ok(None),
        }
    }

    /// Valores da chave primária de uma linha completa.
    pub fn chave_de(&self, linha: &[Valor]) -> Vec<Valor> {
        self.def.chave.iter().map(|&i| linha[i].clone()).collect()
    }

    /// Completa uma linha parcial (`None` = não informado) com os valores padrão e a
    /// numeração automática. Devolve a linha pronta para [`Tabela::inserir`].
    pub fn preencher<P: Paginas + ?Sized>(
        &self,
        p: &P,
        parcial: Vec<Option<Valor>>,
    ) -> Resultado<Vec<Valor>> {
        if parcial.len() != self.def.colunas.len() {
            return Err(self.invalida(format!(
                "esperava {} valores, vieram {}",
                self.def.colunas.len(),
                parcial.len()
            )));
        }
        let mut linha = Vec::with_capacity(parcial.len());
        for (i, (v, c)) in parcial.into_iter().zip(&self.def.colunas).enumerate() {
            let auto = self.def.auto == Some(i);
            linha.push(match v {
                Some(Valor::Nulo) | None if auto => {
                    let cab = Cab::ler(p, self.def.cabecalho)?;
                    let proximo = cab
                        .ultimo_auto
                        .checked_add(1)
                        .ok_or(ErroCatalogo::Corrompido("numeração automática esgotada"))?;
                    Valor::Inteiro(proximo)
                }
                Some(v) => v,
                None => match &c.padrao {
                    Padrao::Nenhum => Valor::Nulo,
                    Padrao::Valor(v) => v.clone(),
                    Padrao::Agora => Valor::DataHora(crate::datahora::agora()),
                },
            });
        }
        Ok(linha)
    }

    /// Linhas gravadas antes de uma coluna ser acrescentada são mais curtas: completa com o
    /// valor padrão da coluna (ou nulo).
    fn ajustar(&self, mut linha: Vec<Valor>) -> Vec<Valor> {
        for c in self.def.colunas.iter().skip(linha.len()) {
            linha.push(match &c.padrao {
                Padrao::Valor(v) => v.clone(),
                _ => Valor::Nulo,
            });
        }
        linha
    }

    /// Linha na versão que valia no LSN `ate` (`u64::MAX` = a mais nova).
    fn resolver<P: Paginas + ?Sized>(
        &self,
        p: &P,
        ponteiro: Ponteiro,
        ate: u64,
    ) -> Resultado<Option<Vec<Valor>>> {
        self.resolver_parcial(p, ponteiro, ate, None)
    }

    /// Como `resolver`, montando só as colunas marcadas em `quer` (as outras vêm NULL).
    fn resolver_parcial<P: Paginas + ?Sized>(
        &self,
        p: &P,
        mut ponteiro: Ponteiro,
        ate: u64,
        quer: Option<&[bool]>,
    ) -> Resultado<Option<Vec<Valor>>> {
        let mut passos = 0u64;
        while !ponteiro.nenhum() {
            let (lsn, removida, anterior, linha) = log::ler_com(p, ponteiro, |v| {
                let linha = (v.lsn <= ate && !v.removida).then(|| {
                    log::dados_completos(p, &v)
                        .and_then(|d| decodificar_linha_parcial(&d, quer).map(|l| self.ajustar(l)))
                });
                (v.lsn, v.removida, v.anterior, linha)
            })?;
            if lsn <= ate {
                return if removida {
                    Ok(None)
                } else {
                    linha.transpose()
                };
            }
            ponteiro = anterior;
            passos += 1;
            // Uma corrente não pode ter mais versões do que cabem no banco.
            if passos > limite_de_versoes(p) {
                return Err(ErroCatalogo::Corrompido("corrente de versões sem fim"));
            }
        }
        Ok(None)
    }

    fn ponteiro_de<P: Paginas + ?Sized>(&self, p: &P, chave: &[Valor]) -> Resultado<Ponteiro> {
        let chave = self.chave_dos_valores(chave)?;
        let cab = Cab::ler(p, self.def.cabecalho)?;
        Ok(
            match arvore::obter_com(p, cab.raiz, &chave, Ponteiro::de_bytes)? {
                Some(pt) => pt?,
                None => Ponteiro::NENHUM,
            },
        )
    }

    /// Busca pela chave primária.
    pub fn obter<P: Paginas + ?Sized>(
        &self,
        p: &P,
        chave: &[Valor],
    ) -> Resultado<Option<Vec<Valor>>> {
        self.obter_em(p, chave, u64::MAX)
    }

    /// Busca pela chave primária **como estava** depois da transação de LSN `lsn`.
    pub fn obter_em<P: Paginas + ?Sized>(
        &self,
        p: &P,
        chave: &[Valor],
        lsn: u64,
    ) -> Resultado<Option<Vec<Valor>>> {
        let ponteiro = self.ponteiro_de(p, chave)?;
        self.resolver(p, ponteiro, lsn)
    }

    /// Todas as versões da linha, da mais nova para a mais antiga.
    pub fn historico<P: Paginas + ?Sized>(
        &self,
        p: &P,
        chave: &[Valor],
    ) -> Resultado<Vec<VersaoLinha>> {
        let mut ponteiro = self.ponteiro_de(p, chave)?;
        let mut versoes = Vec::new();
        while !ponteiro.nenhum() {
            let (v, anterior) = log::ler_com(p, ponteiro, |v| {
                let linha = (!v.removida)
                    .then(|| {
                        log::dados_completos(p, &v)
                            .and_then(|d| decodificar_linha(&d).map(|l| self.ajustar(l)))
                    })
                    .transpose();
                (
                    linha.map(|linha| VersaoLinha {
                        lsn: v.lsn,
                        instante: v.instante,
                        linha,
                    }),
                    v.anterior,
                )
            })?;
            versoes.push(v?);
            ponteiro = anterior;
            if versoes.len() as u64 > limite_de_versoes(p) {
                return Err(ErroCatalogo::Corrompido("corrente de versões sem fim"));
            }
        }
        Ok(versoes)
    }

    /// Percorre as linhas em ordem de chave primária, com `inicio <= chave < fim`. Os limites
    /// podem ser um começo da chave composta (ex.: só a primeira coluna).
    pub fn varrer<'p, P: Paginas + ?Sized>(
        &'p self,
        p: &'p P,
        inicio: Option<&[Valor]>,
        fim: Option<&[Valor]>,
    ) -> Resultado<Varredura<'p, P>> {
        self.varrer_em(p, inicio, fim, u64::MAX)
    }

    /// Como [`Tabela::varrer`], vendo a tabela **como estava** no LSN `lsn`.
    pub fn varrer_em<'p, P: Paginas + ?Sized>(
        &'p self,
        p: &'p P,
        inicio: Option<&[Valor]>,
        fim: Option<&[Valor]>,
        lsn: u64,
    ) -> Resultado<Varredura<'p, P>> {
        let cab = Cab::ler(p, self.def.cabecalho)?;
        let inicio = inicio.map(codificar_chave).transpose()?;
        let fim = fim.map(codificar_chave).transpose()?;
        let cursor = Cursor::novo(p, cab.raiz, inicio.as_deref(), fim.as_deref())?;
        Ok(Varredura {
            tabela: self,
            paginas: siouxdb_transacoes::Lembra::novo(p),
            cursor,
            lsn,
            quer: None,
        })
    }

    /// Como [`Tabela::varrer_em`], com limites já codificados (`fim` exclusivo).
    pub fn varrer_bytes<'p, P: Paginas + ?Sized>(
        &'p self,
        p: &'p P,
        inicio: Option<&[u8]>,
        fim: Option<&[u8]>,
        lsn: u64,
    ) -> Resultado<Varredura<'p, P>> {
        let cab = Cab::ler(p, self.def.cabecalho)?;
        let cursor = Cursor::novo(p, cab.raiz, inicio, fim)?;
        Ok(Varredura {
            tabela: self,
            paginas: siouxdb_transacoes::Lembra::novo(p),
            cursor,
            lsn,
            quer: None,
        })
    }

    /// **Compacta** o histórico: reescreve o log guardando só o que é preciso para ler a
    /// tabela como estava em qualquer LSN `>= manter_desde`. Para cada chave ficam as
    /// versões posteriores a `manter_desde` e a que valia nele (a "base"); chaves
    /// removidas antes de `manter_desde` saem de vez. As páginas do log antigo (e os
    /// transbordos) voltam para o banco.
    ///
    /// Com `manter_desde = u64::MAX` fica só a versão atual de cada linha. Leituras "como
    /// estava" antes de `manter_desde` deixam de ser exatas. Roda numa transação só: a
    /// tabela inteira passa pela memória.
    pub fn compactar<P: PaginasMut + ?Sized>(
        &self,
        tx: &mut P,
        manter_desde: u64,
    ) -> Resultado<ResumoCompactacao> {
        let mut cab = Cab::ler(tx, self.def.cabecalho)?;
        let mut entradas = Vec::new();
        {
            let mut c = Cursor::novo(tx, cab.raiz, None, None)?;
            while let Some(e) =
                c.proximo_com(|k, v| Ponteiro::de_bytes(v).map(|p| (k.to_vec(), p)))?
            {
                entradas.push(e?);
            }
        }
        let mut novo = Pontas::default();
        let mut r = ResumoCompactacao {
            versoes_antes: cab.versoes,
            ..ResumoCompactacao::default()
        };
        let mut linhas = 0;
        for (chave, mut ponteiro) in entradas {
            // Da mais nova para a mais antiga, até a primeira com LSN <= `manter_desde` (a base).
            let mut guardar: Vec<(bool, u64, u64, Vec<u8>)> = Vec::new();
            while !ponteiro.nenhum() {
                let (versao, anterior) = log::ler_com(tx, ponteiro, |v| {
                    let dados = if v.removida {
                        Ok(Vec::new())
                    } else {
                        log::dados_completos(tx, &v).map(|d| d.into_owned())
                    };
                    (
                        dados.map(|d| (v.removida, v.lsn, v.instante, d)),
                        v.anterior,
                    )
                })?;
                let versao = versao?;
                if guardar.len() as u64 > limite_de_versoes(tx) {
                    return Err(ErroCatalogo::Corrompido("corrente de versões sem fim"));
                }
                let base = versao.1 <= manter_desde;
                guardar.push(versao);
                if base {
                    break;
                }
                ponteiro = anterior;
            }
            // Base que é remoção não precisa ficar (antes dela não há nada a ler).
            if guardar
                .last()
                .is_some_and(|(removida, lsn, ..)| *removida && *lsn <= manter_desde)
            {
                guardar.pop();
            }
            if guardar.is_empty() {
                arvore::remover(tx, cab.raiz, &chave)?;
                r.chaves_apagadas += 1;
                continue;
            }
            if !guardar[0].0 {
                linhas += 1;
            }
            let mut anterior = Ponteiro::NENHUM;
            for (removida, lsn, instante, dados) in guardar.iter().rev() {
                anterior = log::anexar(
                    tx, &mut novo, *removida, anterior, *lsn, *instante, &chave, dados,
                )?;
                r.versoes_depois += 1;
            }
            arvore::inserir(tx, cab.raiz, &chave, &anterior.bytes())?;
        }
        log::liberar(tx, cab.pontas.primeira)?;
        cab.pontas = novo;
        cab.versoes = r.versoes_depois;
        cab.linhas = linhas;
        cab.gravar(tx, self.def.cabecalho)?;
        Ok(r)
    }

    /// Quantas linhas e versões a tabela tem.
    pub fn contagem<P: Paginas + ?Sized>(&self, p: &P) -> Resultado<Contagem> {
        let cab = Cab::ler(p, self.def.cabecalho)?;
        Ok(Contagem {
            linhas: cab.linhas,
            versoes: cab.versoes,
        })
    }

    /// Confere a estrutura do índice da chave primária.
    pub fn verificar_indice<P: Paginas + ?Sized>(&self, p: &P) -> Resultado<ResumoArvore> {
        let cab = Cab::ler(p, self.def.cabecalho)?;
        Ok(arvore::verificar(p, cab.raiz)?)
    }
}

/// Linhas de uma tabela em ordem de chave. Ver [`Tabela::varrer`].
pub struct Varredura<'p, P: Paginas + ?Sized> {
    tabela: &'p Tabela,
    paginas: siouxdb_transacoes::Lembra<'p, P>,
    cursor: Cursor<'p, P>,
    lsn: u64,
    quer: Option<Vec<bool>>,
}

impl<P: Paginas + ?Sized> Varredura<'_, P> {
    /// Só monta as colunas marcadas (as outras chegam NULL): poupa copiar textos que a
    /// consulta não usa.
    pub fn so_colunas(mut self, quer: Option<Vec<bool>>) -> Self {
        self.quer = quer;
        self
    }

    /// Próxima linha (pula chaves removidas ou que não existiam no LSN pedido).
    pub fn proxima(&mut self) -> Resultado<Option<Vec<Valor>>> {
        while let Some(ponteiro) = self.cursor.proximo_com(|_, v| Ponteiro::de_bytes(v))? {
            if let Some(linha) = self.tabela.resolver_parcial(
                &self.paginas,
                ponteiro?,
                self.lsn,
                self.quer.as_deref(),
            )? {
                return Ok(Some(linha));
            }
        }
        Ok(None)
    }

    /// Junta todas as linhas restantes.
    pub fn todas(mut self) -> Resultado<Vec<Vec<Valor>>> {
        let mut v = Vec::new();
        while let Some(l) = self.proxima()? {
            v.push(l);
        }
        Ok(v)
    }
}

/// Leitura de um índice sem ir à tabela (veja [`Tabela::varrer_indice`]).
pub struct VarreduraIndice<'p, P: Paginas + ?Sized> {
    tabela: &'p Tabela,
    colunas: &'p [usize],
    cursor: Cursor<'p, P>,
}

impl<P: Paginas + ?Sized> VarreduraIndice<'_, P> {
    /// Próxima linha parcial (colunas do índice e da chave; o resto NULL).
    pub fn proxima(&mut self) -> Resultado<Option<Vec<Valor>>> {
        let Some(k) = self.cursor.proximo_com(|k, _| k.to_vec())? else {
            return Ok(None);
        };
        let def = &self.tabela.def;
        let (valores, resto) = decodificar_chave(&k, self.colunas.len())?;
        let (pk, _) = decodificar_chave(resto, def.chave.len())?;
        let mut linha = vec![Valor::Nulo; def.colunas.len()];
        for (v, &c) in valores.into_iter().zip(self.colunas) {
            linha[c] = v;
        }
        for (v, &c) in pk.into_iter().zip(&def.chave) {
            linha[c] = v;
        }
        Ok(Some(linha))
    }
}

/// Chave de uma entrada de índice: valores indexados + chave primária (para nunca repetir).
fn chave_indice(idx: &DefIndice, linha: &[Valor], chave: &[u8]) -> Resultado<Vec<u8>> {
    let valores: Vec<Valor> = idx.colunas.iter().map(|&i| linha[i].clone()).collect();
    let mut k = codificar_chave(&valores)?;
    k.extend_from_slice(chave);
    Ok(k)
}

/// Menor sequência de bytes maior que todas as que começam com `prefixo` (para varrer um
/// prefixo de chave composta: nenhuma codificação de valor começa com 0xFF).
pub fn fim_do_prefixo(prefixo: &[u8]) -> Vec<u8> {
    let mut f = prefixo.to_vec();
    f.push(0xFF);
    f
}

/// Teto de versões que cabem no banco (para parar correntes em laço num arquivo estragado).
fn limite_de_versoes<P: Paginas + ?Sized>(p: &P) -> u64 {
    p.meta()
        .total_paginas
        .saturating_mul(p.tamanho_conteudo() as u64 / 32 + 1)
}
