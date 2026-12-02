# SiouxDB Studio

Cliente visual do SiouxDB em [Tauri 2](https://tauri.app). Três abas, com o banco aberto:

- **Painel:** monitoramento em tempo real (abaixo);
- **Dados:** tabelas com colunas, chave e índices; grade com filtro (`WHERE`), ordenação por coluna, paginação e **`AS OF`** (a tabela como estava depois de uma confirmação); **edição** por duplo clique (o texto vira o tipo da coluna pelo `CAST`, e valor inválido dá erro sem gravar), linha nova, apagar as marcadas e copiar o `CREATE TABLE`. A linha é achada pela chave primária;
- **SQL:** editor com `Ctrl+Enter` (roda o trecho selecionado, se houver), um resultado por comando, histórico e exportação em CSV. Só leitura roda numa foto do banco; com escrita, tudo vale junto ou nada é gravado.

No topo: **Verificar** (páginas + livro-razão, com a âncora), **Checkpoint** e **Backup** a quente.

## O painel

Uma tela só, atualizada a cada segundo (pausa quando a janela fica oculta):

- **Seis números grandes**, cada um com o gráfico dos últimos 60 s: conexões, operações por segundo, latência p99 (com p50), acerto do cache, gravações por segundo e tamanho do banco;
- **alertas** em amarelo/vermelho, só quando algo passa do limite. Os limites são configuráveis (botão de ajustes);
- **conexões agora** e **saúde**: cifra, fila do escritor, última verificação, último LSN, checkpoint e páginas no WAL, confirmações por `fsync`, backup e réplicas.

Fontes de dados:
- **Arquivo** (`Abrir` / `Novo`): o Studio abre o arquivo `.sdb` e mede as operações que ele próprio faz;
- **Demonstração**: cria um banco temporário cifrado com **3 escritores e 2 leitores ao mesmo tempo** (ondas de carga com picos), para ver o painel funcionando — inclusive fila do escritor e confirmação em grupo. Os arquivos são apagados ao fechar;
- **Servidor** (quando o `sioux-servidor` existir): o mesmo painel, lendo `/painel/fluxo` do servidor, com todas as conexões e botões Cancelar/Derrubar.

`Verificar` lê todas as páginas e confere a verificação de cada uma.

## Rodar

Linux precisa do WebKitGTK (`libwebkit2gtk-4.1-dev`). Depois:

```bash
cd studio/src-tauri
cargo run
```

A interface (`studio/ui/`) é HTML, CSS e JavaScript puros, sem npm. Aberta direto no navegador ela mostra uma **prévia com dados simulados** (marcada no rodapé), útil para mexer no visual: `python3 -m http.server -d studio/ui` e abra `http://127.0.0.1:8000/#demonstracao`.

## Como está organizado

- `src-tauri/src/nucleo.rs`: sessão, coleta a cada segundo, verificação e carga de demonstração, sem nada de janela (testado com `cargo test`);
- `src-tauri/src/dados.rs`: objetos, editor SQL, página de tabela e edição de linhas, tudo pelo SQL do motor (testado com `cargo test`);
- `src-tauri/src/main.rs`: os comandos que a interface chama (os de dados rodam fora da thread da janela);
- `ui/dados.js`: abas Dados e SQL;
- as métricas vêm do crate `siouxdb-metricas` (histograma sem trava, séries de 60 s, alertas) — o mesmo que o modo servidor vai usar.
