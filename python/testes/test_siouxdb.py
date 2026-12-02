import threading
from decimal import Decimal

import pytest

import siouxdb


@pytest.fixture
def bd(tmp_path):
    b = siouxdb.Banco(tmp_path / "t.sdb", senha=b"segredo-de-teste")
    yield b
    b.fechar()


def test_ciclo_e_tipos(bd):
    bd.executar("CREATE TABLE c (id SERIAL PRIMARY KEY, nome TEXT NOT NULL, saldo DECIMAL, ativo BOOLEAN, foto BYTES, nota REAL)")
    r = bd.executar("INSERT INTO c (nome, saldo, ativo, foto, nota) VALUES (?, ?, ?, ?, ?) RETURNING id",
                    ["Ana", Decimal("10.55"), True, b"\x00\x01", 1.5])
    assert r[0]["linhas"] == [(1,)] and r[0]["ultimo_id"] == 1
    cols, linhas = bd.consultar("SELECT nome, saldo, ativo, foto, nota, NULL FROM c WHERE id = ?", [1])
    assert cols[:2] == ["nome", "saldo"]
    assert linhas == [("Ana", Decimal("10.55"), True, b"\x00\x01", 1.5, None)]


def test_muitos_lote_e_atomicidade(bd):
    bd.executar("CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)")
    assert bd.executar_muitos("INSERT INTO t VALUES (?, ?)", [[i, f"v{i}"] for i in range(1000)]) == 1000
    with pytest.raises(siouxdb.Erro, match="não existe"):
        bd.lote([("DELETE FROM t WHERE id < ?", [500]), ("INSERT INTO nada VALUES (1)", [])])
    assert bd.consultar("SELECT COUNT(*) FROM t")[1] == [(1000,)]  # o DELETE foi desfeito junto
    assert bd.lote([("DELETE FROM t WHERE id < ?", [10]), ("UPDATE t SET v = ? WHERE id = ?", ["x", 10])]) == [10, 1]


def test_consultar_nao_grava_e_erros_claros(bd):
    bd.executar("CREATE TABLE t (id INTEGER PRIMARY KEY, n INTEGER)")
    with pytest.raises(siouxdb.Erro, match="leitura"):
        bd.consultar("DELETE FROM t")
    with pytest.raises(siouxdb.Erro):
        bd.executar("INSERT INTO t VALUES (1, 'texto')")  # mais rígido que o SQLite
    with pytest.raises(siouxdb.Erro, match="Python"):
        bd.executar("INSERT INTO t VALUES (?, ?)", [1, object()])


def test_reabrir_senha_e_verificar(tmp_path):
    caminho = tmp_path / "x.sdb"
    with siouxdb.Banco(caminho, senha=b"abc12345") as b:
        b.executar("CREATE TABLE t (id INTEGER PRIMARY KEY); INSERT INTO t VALUES (1), (2)")
        ancora = b.ancora()
    with pytest.raises(siouxdb.Erro):
        siouxdb.Banco(caminho, senha=b"errada")
    with siouxdb.Banco(caminho, senha=b"abc12345") as b:
        assert b.consultar("SELECT COUNT(*) FROM t")[1] == [(2,)]
        assert b.verificar() == [] and b.ancora() == ancora
    with pytest.raises(siouxdb.Erro, match="fechado"):
        b.consultar("SELECT 1")


def test_threads(bd):
    bd.executar("CREATE TABLE t (id SERIAL PRIMARY KEY, th INTEGER)")

    def gravar(n):
        for _ in range(50):
            bd.executar("INSERT INTO t (th) VALUES (?)", [n])

    ts = [threading.Thread(target=gravar, args=(i,)) for i in range(4)]
    for t in ts:
        t.start()
    for t in ts:
        t.join()
    assert bd.consultar("SELECT th, COUNT(*) FROM t GROUP BY 1 ORDER BY 1")[1] == [(i, 50) for i in range(4)]
