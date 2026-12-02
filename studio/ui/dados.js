// SiouxDB Studio — abas Dados (tabelas, grade, edição) e SQL (editor, resultados, histórico).
// Usa `api`, `$`, `esc`, `num` e `avisar` do app.js.
"use strict";

let abaAtual = "painel";
let objetos = [];            // tabelas do banco aberto
let objetosCarregados = false;
let tabelaAtual = null;      // TabelaInfo escolhida
let paginaAtual = null;      // resposta de pagina_tabela
let ordem = { coluna: null, desc: false };
let deslocamento = 0;
const POR_PAGINA = 200;
let resultadosSql = [];
let resultadoVisivel = 0;
let editando = null;         // { linha, coluna, td }

// ---------- abas ----------
function trocarAba(aba, peloUsuario = false) {
  abaAtual = aba;
  document.querySelectorAll("#abas [data-aba]").forEach((b) => b.setAttribute("aria-selected", String(b.dataset.aba === aba)));
  const temSessao = !$("abas").hidden;
  $("painel").hidden = !temSessao || aba !== "painel";
  $("dados").hidden = !temSessao || aba !== "dados";
  $("sql").hidden = !temSessao || aba !== "sql";
  if (temSessao && aba === "dados" && !objetosCarregados) carregarObjetos();
  if (peloUsuario && aba === "sql") $("editor").focus();
}
document.querySelectorAll("#abas [data-aba]").forEach((b) => b.addEventListener("click", () => trocarAba(b.dataset.aba, true)));

// Chamado pelo app.js quando abre/fecha banco.
function sessaoMudou(temSessao, mudouBanco) {
  $("abas").hidden = !temSessao;
  if (mudouBanco) {
    objetos = []; objetosCarregados = false; tabelaAtual = null; paginaAtual = null; deslocamento = 0;
    $("arvore").innerHTML = "";
    $("titulo-tabela").textContent = "Escolha uma tabela";
    $("grade-rolagem").innerHTML = `<p class="nota centro">Escolha uma tabela à esquerda.</p>`;
    acoesTabela(false);
  }
  trocarAba(temSessao ? abaAtual : "painel");
}

// ---------- árvore de tabelas ----------
async function carregarObjetos() {
  objetosCarregados = true;
  try {
    objetos = await api("objetos");
    desenharArvore();
    if (tabelaAtual) {
      tabelaAtual = objetos.find((t) => t.nome === tabelaAtual.nome) || null;
      if (!tabelaAtual) acoesTabela(false);
    }
  } catch (e) { avisar(String(e)); }
}

function desenharArvore() {
  const f = $("filtro-objetos").value.trim().toLowerCase();
  const lista = objetos.filter((t) => !f || t.nome.includes(f));
  if (!objetos.length) {
    $("arvore").innerHTML = `<li class="nota">Nenhuma tabela. Crie uma na aba SQL.</li>`;
    return;
  }
  $("arvore").innerHTML = lista.map((t) => `
    <li class="${tabelaAtual && tabelaAtual.nome === t.nome ? "escolhida" : ""}">
      <details ${tabelaAtual && tabelaAtual.nome === t.nome ? "open" : ""}>
        <summary data-tabela="${esc(t.nome)}"><span class="nome-tabela">${esc(t.nome)}</span></summary>
        <ul>
          ${t.colunas.map((c) => `<li class="coluna" title="${c.padrao != null ? "padrão: " + esc(c.padrao) : ""}">
            ${c.chave ? `<span class="chave" title="chave primária">🔑</span>` : ""}<span>${esc(c.nome)}</span>
            <code>${c.auto ? "SERIAL" : esc(c.tipo)}${c.nao_nulo && !c.chave ? " NOT NULL" : ""}</code></li>`).join("")}
          ${t.indices.map((i) => `<li class="indice"><span>${i.unico ? "único" : "índice"} ${esc(i.nome)}</span><code>(${i.colunas.map(esc).join(", ")})</code></li>`).join("")}
        </ul>
      </details>
    </li>`).join("") || `<li class="nota">Nada com “${esc(f)}”.</li>`;
}
$("filtro-objetos").addEventListener("input", desenharArvore);
$("arvore").addEventListener("click", (ev) => {
  const s = ev.target.closest("summary[data-tabela]");
  if (!s) return;
  const t = objetos.find((x) => x.nome === s.dataset.tabela);
  if (t && (!tabelaAtual || tabelaAtual.nome !== t.nome)) {
    tabelaAtual = t; ordem = { coluna: null, desc: false }; deslocamento = 0;
    $("grade-filtro").value = ""; $("grade-asof").value = "";
    carregarPagina();
    setTimeout(desenharArvore, 0);
  }
});

function acoesTabela(ligar) {
  ["nova-linha", "apagar-linhas", "ddl"].forEach((a) => (document.querySelector(`[data-acao="${a}"]`).disabled = !ligar));
}

// ---------- grade da tabela ----------
async function carregarPagina() {
  if (!tabelaAtual) return;
  const asof = $("grade-asof").value.trim();
  const pedido = {
    tabela: tabelaAtual.nome,
    filtro: $("grade-filtro").value.trim() || null,
    ordem: ordem.coluna, desc: ordem.desc,
    deslocamento, limite: POR_PAGINA,
    como_estava: asof === "" ? null : Number(asof),
  };
  try {
    paginaAtual = await api("pagina_tabela", { pedido });
    $("titulo-tabela").textContent = tabelaAtual.nome + (asof !== "" ? ` (como estava no LSN ${asof})` : "");
    acoesTabela(true);
    // Histórico (AS OF) é só leitura.
    document.querySelector('[data-acao="nova-linha"]').disabled = asof !== "";
    document.querySelector('[data-acao="apagar-linhas"]').disabled = asof !== "" || !paginaAtual.chave.length;
    desenharGrade();
  } catch (e) { avisar(String(e)); }
}

function desenharGrade() {
  const p = paginaAtual, r = p.resultado;
  const ate = Math.min(deslocamento + r.linhas.length, p.total);
  $("grade-info").textContent = p.total ? `${num.format(deslocamento + 1)}–${num.format(ate)} de ${num.format(p.total)} · ${r.ms.toFixed(1)} ms` : `nenhuma linha · ${r.ms.toFixed(1)} ms`;
  document.querySelector('[data-acao="pagina-anterior"]').disabled = deslocamento === 0;
  document.querySelector('[data-acao="pagina-seguinte"]').disabled = ate >= p.total;
  const podeEditar = p.chave.length > 0 && $("grade-asof").value.trim() === "";
  const cab = r.colunas.map((c, i) => {
    const seta = ordem.coluna === c ? (ordem.desc ? " ▼" : " ▲") : "";
    const k = p.chave.includes(i) ? `<span class="chave" title="chave primária">🔑</span>` : "";
    return `<th data-ordem="${esc(c)}" class="${r.numericas[i] ? "num" : ""}" title="Clique para ordenar">${k}${esc(c)}${seta}</th>`;
  }).join("");
  const linhas = r.linhas.map((l, li) => `<tr data-linha="${li}">
      <td class="marcar">${podeEditar ? `<input type="checkbox" data-selecionar="${li}" aria-label="Selecionar linha">` : ""}</td>
      ${l.map((v, ci) => celula(v, r.numericas[ci], podeEditar)).join("")}</tr>`).join("");
  $("grade-rolagem").innerHTML = `<table class="grade"><thead><tr><th class="marcar"></th>${cab}</tr></thead><tbody>${linhas}</tbody></table>`
    + (r.linhas.length ? "" : `<p class="nota centro">Nenhuma linha${$("grade-filtro").value.trim() ? " com esse filtro" : ""}.</p>`);
}

function celula(v, numerica, editavel) {
  const cls = [numerica ? "num" : "", v == null ? "nulo" : "", editavel ? "editavel" : ""].filter(Boolean).join(" ");
  const texto = v == null ? "NULL" : v;
  const curto = texto.length > 200 ? texto.slice(0, 200) + "…" : texto;
  return `<td class="${cls}" title="${esc(texto.length > 60 ? texto : "")}">${esc(curto)}</td>`;
}

$("grade-rolagem").addEventListener("click", (ev) => {
  const th = ev.target.closest("th[data-ordem]");
  if (!th || editando) return;
  const c = th.dataset.ordem;
  ordem = ordem.coluna === c ? { coluna: c, desc: !ordem.desc } : { coluna: c, desc: false };
  deslocamento = 0;
  carregarPagina();
});

$("grade-filtros").addEventListener("submit", (ev) => {
  ev.preventDefault();
  deslocamento = 0;
  carregarPagina();
});

// Edição no lugar (duplo clique).
$("grade-rolagem").addEventListener("dblclick", (ev) => {
  const td = ev.target.closest("td.editavel");
  if (!td || editando) return;
  const tr = td.closest("tr");
  const li = Number(tr.dataset.linha);
  const ci = td.cellIndex - 1;
  const atualValor = paginaAtual.resultado.linhas[li][ci];
  const coluna = paginaAtual.resultado.colunas[ci];
  editando = { li, ci, td };
  td.classList.add("editando");
  td.innerHTML = `<div class="edicao"><input type="text" value="${esc(atualValor ?? "")}" spellcheck="false">
    <label title="Gravar NULL"><input type="checkbox" ${atualValor == null ? "checked" : ""}> NULL</label></div>`;
  const campo = td.querySelector('input[type="text"]');
  const nulo = td.querySelector('input[type="checkbox"]');
  campo.focus(); campo.select();
  campo.addEventListener("input", () => { if (campo.value !== "") nulo.checked = false; });
  const terminar = async (gravar) => {
    if (!editando) return;
    const e = editando; editando = null;
    if (!gravar) { td.outerHTML = celula(atualValor, paginaAtual.resultado.numericas[ci], true); return; }
    const valor = nulo.checked ? null : campo.value;
    const chave = paginaAtual.chave.map((k) => paginaAtual.resultado.linhas[e.li][k]);
    try {
      const nova = await api("gravar_celula", { tabela: tabelaAtual.nome, chave, coluna, valor });
      paginaAtual.resultado.linhas[e.li] = nova;
      avisar(`${coluna} gravado.`, true);
    } catch (erro) {
      avisar(String(erro));
    }
    desenharGrade();
  };
  campo.addEventListener("keydown", (k) => {
    if (k.key === "Enter") { k.preventDefault(); terminar(true); }
    if (k.key === "Escape") { k.preventDefault(); terminar(false); }
  });
  nulo.addEventListener("keydown", (k) => { if (k.key === "Enter") { k.preventDefault(); terminar(true); } if (k.key === "Escape") terminar(false); });
  td.addEventListener("focusout", (f) => { if (!td.contains(f.relatedTarget)) terminar(false); });
});

function linhasSelecionadas() {
  return [...document.querySelectorAll("[data-selecionar]:checked")].map((c) => Number(c.dataset.selecionar));
}

function abrirNovaLinha() {
  $("linha-tabela").textContent = tabelaAtual.nome;
  $("campos-linha").innerHTML = tabelaAtual.colunas.map((c) => `
    <label><span>${c.chave ? "🔑 " : ""}${esc(c.nome)} <code>${c.auto ? "automático" : esc(c.tipo)}${c.nao_nulo && !c.chave ? " · obrigatório" : ""}</code></span>
      <input name="${esc(c.nome)}" type="text" autocomplete="off" spellcheck="false" placeholder="${c.padrao != null ? "padrão: " + esc(c.padrao) : c.auto ? "próximo número" : ""}"></label>`).join("");
  $("dialogo-linha").showModal();
}

$("dialogo-linha").addEventListener("close", async () => {
  if ($("dialogo-linha").returnValue !== "salvar") return;
  const valores = tabelaAtual.colunas
    .map((c) => [c.nome, $("form-linha").elements[c.nome].value])
    .filter(([, v]) => v !== "")
    .map(([n, v]) => [n, v]);
  try {
    await api("inserir_linha", { tabela: tabelaAtual.nome, valores });
    avisar("Linha inserida.", true);
    carregarPagina();
  } catch (e) { avisar(String(e)); }
});

async function apagarSelecionadas() {
  const sel = linhasSelecionadas();
  if (!sel.length) { avisar("Marque as linhas que quer apagar (coluna da esquerda)."); return; }
  if (!confirmar(`Apagar ${sel.length} linha(s) de ${tabelaAtual.nome}? O histórico (AS OF) continua guardando como estavam.`)) return;
  const chaves = sel.map((li) => paginaAtual.chave.map((k) => paginaAtual.resultado.linhas[li][k]));
  try {
    const n = await api("apagar_linhas", { tabela: tabelaAtual.nome, chaves });
    avisar(`${num.format(n)} linha(s) apagada(s).`, true);
    carregarPagina();
  } catch (e) { avisar(String(e)); }
}

// Confirmação sem `window.confirm` (bloqueia a janela no Tauri): segundo clique confirma.
let pendente = null;
function confirmar(texto) {
  if (pendente === texto) { pendente = null; return true; }
  pendente = texto;
  avisar(texto + " Clique de novo para confirmar.");
  setTimeout(() => { if (pendente === texto) pendente = null; }, 6000);
  return false;
}

// ---------- SQL ----------
function historico() {
  try { return JSON.parse(localStorage.getItem("studio.historico") || "[]"); } catch { return []; }
}
function guardarHistorico(sql) {
  const h = [sql, ...historico().filter((x) => x !== sql)].slice(0, 30);
  try { localStorage.setItem("studio.historico", JSON.stringify(h)); } catch { /* sem armazenamento */ }
  desenharHistorico();
}
function desenharHistorico() {
  $("historico").innerHTML = `<option value="">Histórico…</option>` +
    historico().map((s, i) => `<option value="${i}">${esc(s.replace(/\s+/g, " ").slice(0, 90))}</option>`).join("");
}
$("historico").addEventListener("change", () => {
  const i = $("historico").value;
  if (i === "") return;
  $("editor").value = historico()[Number(i)];
  $("historico").value = "";
  $("editor").focus();
});

async function rodarSql() {
  const ed = $("editor");
  const trecho = ed.selectionStart !== ed.selectionEnd ? ed.value.slice(ed.selectionStart, ed.selectionEnd) : ed.value;
  const sql = trecho.trim();
  if (!sql) return;
  $("sql-info").textContent = "rodando…";
  try {
    resultadosSql = await api("executar_sql", { sql });
    resultadoVisivel = Math.max(0, resultadosSql.findIndex((r) => r.colunas.length));
    guardarHistorico(sql);
    const t = resultadosSql.reduce((a, r) => Math.max(a, r.ms), 0);
    $("sql-info").textContent = `${resultadosSql.length} comando(s) · ${t.toFixed(1)} ms`;
    desenharResultados();
    // Mudou o esquema? A árvore recarrega.
    if (/\b(create|drop|alter)\b/i.test(sql)) objetosCarregados = false;
  } catch (e) {
    $("sql-info").textContent = "";
    resultadosSql = [];
    $("abas-resultado").innerHTML = "";
    $("resultado-sql").innerHTML = `<pre class="erro-sql">${esc(String(e))}</pre>`;
    document.querySelector('[data-acao="exportar-csv"]').disabled = true;
  }
}

function desenharResultados() {
  $("abas-resultado").innerHTML = resultadosSql.length > 1 ? resultadosSql.map((r, i) =>
    `<button data-resultado="${i}" aria-selected="${i === resultadoVisivel}">${i + 1}. ${esc(r.comando.split(/\s+/)[0].toUpperCase())}${r.colunas.length ? ` (${num.format(r.linhas.length)})` : ""}</button>`).join("") : "";
  const r = resultadosSql[resultadoVisivel];
  document.querySelector('[data-acao="exportar-csv"]').disabled = !r || !r.colunas.length;
  if (!r) { $("resultado-sql").innerHTML = ""; return; }
  if (!r.colunas.length) {
    $("resultado-sql").innerHTML = `<p class="nota centro">${num.format(r.afetadas)} linha(s) afetada(s)${r.ultimo_id != null ? ` · último id ${num.format(r.ultimo_id)}` : ""} · ${r.ms.toFixed(1)} ms</p>`;
    return;
  }
  const cab = r.colunas.map((c, i) => `<th class="${r.numericas[i] ? "num" : ""}">${esc(c)}</th>`).join("");
  const corpo = r.linhas.map((l) => `<tr>${l.map((v, i) => celula(v, r.numericas[i], false)).join("")}</tr>`).join("");
  $("resultado-sql").innerHTML = `<table class="grade"><thead><tr>${cab}</tr></thead><tbody>${corpo}</tbody></table>
    <p class="nota">${num.format(r.linhas.length)} linha(s)${r.truncado ? " — mostrando as primeiras 5.000; use LIMIT/OFFSET para ver o resto" : ""}${r.afetadas ? ` · ${num.format(r.afetadas)} afetada(s)` : ""}</p>`;
}
$("abas-resultado").addEventListener("click", (ev) => {
  const b = ev.target.closest("[data-resultado]");
  if (!b) return;
  resultadoVisivel = Number(b.dataset.resultado);
  desenharResultados();
});

$("editor").addEventListener("keydown", (ev) => {
  if ((ev.ctrlKey || ev.metaKey) && ev.key === "Enter") { ev.preventDefault(); rodarSql(); }
  // Tab insere espaços em vez de sair do editor.
  if (ev.key === "Tab" && !ev.shiftKey) {
    ev.preventDefault();
    const e = ev.target, i = e.selectionStart;
    e.setRangeText("  ", i, e.selectionEnd, "end");
  }
});

function csv() {
  const r = resultadosSql[resultadoVisivel];
  const campo = (v) => v == null ? "" : /[";\n\r]/.test(v) ? `"${v.replace(/"/g, '""')}"` : v;
  const texto = [r.colunas.map(campo).join(";"), ...r.linhas.map((l) => l.map(campo).join(";"))].join("\r\n");
  const a = document.createElement("a");
  a.href = URL.createObjectURL(new Blob(["﻿" + texto], { type: "text/csv;charset=utf-8" }));
  a.download = "resultado.csv";
  a.click();
  setTimeout(() => URL.revokeObjectURL(a.href), 1000);
}

// ---------- ações (chamadas pelo app.js) ----------
async function acaoDados(acao) {
  switch (acao) {
    case "recarregar-objetos": await carregarObjetos(); return true;
    case "nova-linha": abrirNovaLinha(); return true;
    case "apagar-linhas": await apagarSelecionadas(); return true;
    case "ddl":
      try { await navigator.clipboard.writeText(tabelaAtual.ddl); avisar("DDL copiado.", true); }
      catch { $("editor").value = tabelaAtual.ddl; trocarAba("sql", true); avisar("DDL colocado no editor SQL."); }
      return true;
    case "pagina-anterior": deslocamento = Math.max(0, deslocamento - POR_PAGINA); carregarPagina(); return true;
    case "pagina-seguinte": deslocamento += POR_PAGINA; carregarPagina(); return true;
    case "rodar-sql": await rodarSql(); return true;
    case "exportar-csv": csv(); return true;
  }
  return false;
}

desenharHistorico();
