//! Esqueleto de microserviço com o SiouxDB embutido (sem HTTP, para caber numa tela).
//! Guia completo em `docs/GUIA_MICROSERVICO.md`; um serviço HTTP de verdade está em
//! `exemplos/microservico`.
//!
//! `cargo run --release -p siouxdb --example servico_minimo -- /tmp/pedidos.sdb`

use siouxdb::catalogo::Valor;
use siouxdb::manutencao::{ConfigBackup, ConfigManutencao};
use siouxdb::transacoes::{Config, Sincronia};
use std::sync::Arc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let caminho = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "pedidos.sdb".into());
    // 1. Abrir uma vez e compartilhar (um processo por arquivo; o banco é Send + Sync).
    let senha = std::env::var("SIOUX_SENHA").ok();
    let config = Config {
        // Total: nada confirmado se perde. Normal: mais rápido; numa queda de energia podem
        // sumir as confirmações desde o último checkpoint (nunca metade de uma).
        sincronia: Sincronia::Total,
        ..Config::default()
    };
    let banco = Arc::new(siouxdb::abrir_ou_criar(
        caminho.as_ref(),
        senha.as_deref().map(str::as_bytes),
        config,
    )?);

    // 2. Esquema idempotente: roda em toda subida (vários comandos = uma transação).
    let mut tx = banco.escrever()?;
    siouxdb::sql::executar(
        &mut tx,
        "CREATE TABLE IF NOT EXISTS pedidos (
             id SERIAL PRIMARY KEY, cliente TEXT NOT NULL, total DECIMAL NOT NULL,
             situacao TEXT NOT NULL DEFAULT 'aberto', criado DATAHORA DEFAULT CURRENT_TIMESTAMP);
         CREATE INDEX IF NOT EXISTS pedidos_cliente ON pedidos (cliente)",
        &[],
    )?;
    tx.confirmar()?;

    // 3. Manutenção em segundo plano: compacta o histórico e faz backup testado.
    let pasta_backup = std::path::Path::new(&caminho).with_extension("backups");
    let _manutencao = siouxdb::manutencao::iniciar(
        Arc::clone(&banco),
        ConfigManutencao {
            backup: Some(ConfigBackup {
                senha_para_testar: senha.clone().map(String::into_bytes),
                ..ConfigBackup::em(pasta_backup)
            }),
            ..Default::default()
        },
    );

    // 4. Escritas de várias threads (uma de cada vez, em fila justa) e leituras em paralelo
    // (cada leitura vê uma foto e nunca espera escritor).
    let mut threads = Vec::new();
    for t in 0..4 {
        let banco = Arc::clone(&banco);
        threads.push(std::thread::spawn(
            move || -> siouxdb::sql::Resultado<i64> {
                let mut ultimo = 0;
                for i in 0..25 {
                    let mut tx = banco
                        .escrever()
                        .map_err(|e| siouxdb::sql::ErroSql::Semantica(e.to_string()))?;
                    let r = siouxdb::sql::executar(
                        &mut tx,
                        "INSERT INTO pedidos (cliente, total) VALUES (?, ?) RETURNING id",
                        &[Valor::Texto(format!("cliente {t}")), Valor::Inteiro(10 + i)],
                    )?;
                    tx.confirmar()
                        .map_err(|e| siouxdb::sql::ErroSql::Semantica(e.to_string()))?;
                    if let Some(Valor::Inteiro(id)) = r[0].linhas.first().and_then(|l| l.first()) {
                        ultimo = *id;
                    }
                }
                Ok(ultimo)
            },
        ));
    }
    for t in threads {
        let ultimo = t.join().expect("thread")?;
        println!("thread terminou; último id = {ultimo}");
    }

    // Upsert e leitura.
    let mut tx = banco.escrever()?;
    siouxdb::sql::executar(
        &mut tx,
        "INSERT INTO pedidos (id, cliente, total) VALUES (1, 'cliente 0', 99)
         ON CONFLICT (id) DO UPDATE SET total = excluded.total, situacao = 'alterado'",
        &[],
    )?;
    tx.confirmar()?;
    let leitura = banco.ler()?;
    let s = siouxdb::sql::consultar(
        &leitura,
        "SELECT cliente, COUNT(*) AS n, SUM(total) AS soma FROM pedidos GROUP BY cliente ORDER BY cliente",
        &[],
    )?;
    for l in &s.linhas {
        println!("{l:?}");
    }
    drop(leitura);

    // 5. Prova de integridade: guarde a âncora fora do banco (log, outro serviço) e confira
    // depois — pega página alterada e arquivo que voltou no tempo.
    let ancora = banco.ancora()?;
    let r = banco.verificar_razao(ancora.as_ref())?;
    println!("razão: {} confirmações, ok = {}", r.confirmacoes, r.ok());

    // 6. Ao sair (SIGTERM): checkpoint, para o próximo início não precisar refazer o WAL.
    banco.checkpoint()?;
    Ok(())
}
