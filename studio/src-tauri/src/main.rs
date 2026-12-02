//! SiouxDB Studio.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod dados;
mod nucleo;

use nucleo::{PainelResposta, Resumo, Studio, Verificacao};
use siouxdb::metricas::LimitesAlerta;
use std::sync::Arc;
use tauri::State;

type Estado<'a> = State<'a, Arc<Studio>>;

#[tauri::command]
fn abrir(estado: Estado<'_>, caminho: String, senha: Option<String>) -> Result<Resumo, String> {
    estado.abrir(&caminho, senha.as_deref())
}

#[tauri::command]
fn criar(
    estado: Estado<'_>,
    caminho: String,
    kb: u32,
    senha: Option<String>,
) -> Result<Resumo, String> {
    estado.criar(&caminho, kb, senha.as_deref())
}

#[tauri::command]
fn demonstracao(estado: Estado<'_>) -> Result<Resumo, String> {
    estado.demonstracao()
}

#[tauri::command]
fn fechar(estado: Estado<'_>) {
    estado.fechar();
}

#[tauri::command]
fn painel(estado: Estado<'_>) -> Option<PainelResposta> {
    estado.painel()
}

#[tauri::command]
fn verificar(estado: Estado<'_>) -> Result<Verificacao, String> {
    estado.verificar()
}

// Dados: rodam fora da thread da janela (consulta demorada não trava a tela).
#[tauri::command(async)]
fn objetos(estado: Estado<'_>) -> Result<Vec<dados::TabelaInfo>, String> {
    dados::objetos(&*estado.banco()?)
}

#[tauri::command(async)]
fn executar_sql(estado: Estado<'_>, sql: String) -> Result<Vec<dados::ResultadoSql>, String> {
    dados::executar(&*estado.banco()?, &sql)
}

#[tauri::command(async)]
fn pagina_tabela(estado: Estado<'_>, pedido: dados::PedidoPagina) -> Result<dados::Pagina, String> {
    dados::pagina(&*estado.banco()?, &pedido)
}

#[tauri::command(async)]
fn gravar_celula(
    estado: Estado<'_>,
    tabela: String,
    chave: Vec<Option<String>>,
    coluna: String,
    valor: Option<String>,
) -> Result<Vec<Option<String>>, String> {
    dados::gravar_celula(&*estado.banco()?, &tabela, &chave, &coluna, valor)
}

#[tauri::command(async)]
fn inserir_linha(
    estado: Estado<'_>,
    tabela: String,
    valores: Vec<(String, Option<String>)>,
) -> Result<Vec<Option<String>>, String> {
    dados::inserir_linha(&*estado.banco()?, &tabela, &valores)
}

#[tauri::command(async)]
fn apagar_linhas(
    estado: Estado<'_>,
    tabela: String,
    chaves: Vec<Vec<Option<String>>>,
) -> Result<u64, String> {
    dados::apagar_linhas(&*estado.banco()?, &tabela, &chaves)
}

#[tauri::command(async)]
fn backup(estado: Estado<'_>, destino: String) -> Result<u64, String> {
    estado.backup(&destino)
}

#[tauri::command(async)]
fn checkpoint(estado: Estado<'_>) -> Result<Resumo, String> {
    estado.checkpoint()
}

#[tauri::command]
fn definir_limites(estado: Estado<'_>, limites: LimitesAlerta) {
    estado.definir_limites(limites);
}

fn main() {
    let studio = Studio::novo();
    Studio::iniciar_coleta(&studio);
    tauri::Builder::default()
        .manage(studio)
        .invoke_handler(tauri::generate_handler![
            abrir,
            criar,
            demonstracao,
            fechar,
            painel,
            verificar,
            definir_limites,
            objetos,
            executar_sql,
            pagina_tabela,
            gravar_celula,
            inserir_linha,
            apagar_linhas,
            backup,
            checkpoint
        ])
        .run(tauri::generate_context!())
        .expect("falha ao iniciar o SiouxDB Studio");
}
