# Matriz de áudio

## Modelo

Cada programa tem **N canais de entrada** (N ≥ 16), identificados por índice (1..N) e por nome. Cada destino tem uma ou mais **faixas**; cada faixa tem M canais de saída (RTMP: M = 2). Uma faixa é definida por uma matriz `M × N` de **contribuições**:

```
saida[m] = Σ_n  ganho_linear(m, n) · entrada[n]     (célula com mute ⇒ 0)
```

- Par estéreo 3–4: `L ← 3 (0 dB)`, `R ← 4 (0 dB)`.
- Mono 5 duplicado: `L ← 5 (0 dB)`, `R ← 5 (0 dB)`.
- Internacional + narração PT: `L ← 1 (0 dB) + 7 (−3 dB)`, `R ← 2 (0 dB) + 7 (−3 dB)`.

Implementação prevista: `audiomixmatrix` (GStreamer) com `matrix` = os ganhos lineares; trocar a matriz em runtime não reinicia o pipeline. *[E: confirmar se a troca é sem clique; senão, rampa curta]*

## Regras de ganho e saturação

- Processamento em float 32 bits; não há clipping interno.
- A conversão final para o encoder **satura** (hard clip) em ±1,0. Cada clipping incrementa um contador por faixa, exposto na API e logado em WARN com rate limit.
- **Nenhum** compressor, limiter ou normalização é aplicado sem configuração explícita.
- A soma de canais não é normalizada automaticamente: quem configura a matriz decide os ganhos.

## Persistência

Mapas e mixes ficam no YAML do programa (veja `config/examples/`), com nomes estáveis por canal. "Presets" de mix podem ser salvos e reaplicados a outros destinos do mesmo programa.

## Validação

`poc/tools/analisar_canais.py` + `expected.json` por destino: cada canal de saída deve conter exatamente as frequências das contribuições configuradas, no nível previsto.
