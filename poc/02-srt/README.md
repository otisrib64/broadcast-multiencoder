# PoC 02 — entrada SRT com 16 canais e sync A/V

Esta prova cobre a Etapa 4 do plano: um emissor ao vivo produz vídeo 1080p59,94 ou 1080i59,94 TFF, oito PIDs AAC estéreo com 16 tons discretos e um marcador de sincronismo; o embrião do motor recebe o MPEG-TS por SRT, aplica um mapa explícito de PID/canal, reencoda o vídeo e grava novamente os oito pares sem depender da ordem de descoberta dos pads.

As frequências e o nível dos 16 tons vêm diretamente de [`../01-sintetica/canais.py`](../01-sintetica/canais.py). A validação reutiliza [`../tools/analisar_canais.py`](../tools/analisar_canais.py). O analisador mede somente as frequências declaradas em `expected_ts.json`; assim, o bip de 3000 Hz fica explicitamente fora da classificação de identidade e não pode ser confundido com troca, soma ou vazamento entre os tons.

## Como executar

Construa antes a imagem de desenvolvimento conforme a PoC 01. Na raiz do repositório, rode a versão progressiva:

```bash
poc/02-srt/rodar_etapa4.sh --formato p --duracao 12
```

Para 1080i59,94 TFF:

```bash
poc/02-srt/rodar_etapa4.sh --formato i --duracao 12
```

O script roda no host e cria uma rede Docker temporária. O motor entra como listener e o emissor como caller; ambos usam `--user "$(id -u):$(id -g)" -e HOME=/tmp`. Ao final, ele executa a análise dos 16 canais, a medição de sync e o `ffprobe`, imprime um resumo e remove containers e rede pelo `trap`.

Emissor, motor e runner aceitam `--compensar-atraso-aac-amostras`; o padrão é 1024 amostras a 48 kHz (21,333 ms) e `0` desliga a compensação.

Os artefatos principais são:

- `out/etapa4_p.ts` ou `out/etapa4_i.ts`;
- `out/analise_etapa4_<formato>.json`;
- `out/sync_etapa4_<formato>.json`;
- `out/expected_ts.json`, gerado por `canais.py` quando ainda não existe.

## Mapa e pipeline do motor

`mapa_entrada.json` contém 16 entradas `{pid, canal_origem, para}`. O motor valida que os destinos cobrem exatamente `1..16`, reserva os 16 pads do `interleave` nessa ordem e só então liga cada canal decodificado. A ordem de chegada dos pads do `tsdemux` não participa do roteamento.

Cada par de saída recebe uma matriz 2×16 de seleção. O motor primeiro tenta preencher `audiomixmatrix.matrix` pela API PyGObject com `GObject.Value`/`Gst.ValueArray`. Se o binding rejeitar a matriz, usa `audioconvert mix-matrix` com a mesma matriz e registra `matrix_backend` em JSON. O backend efetivamente usado aparece também no evento `pipeline_started`.

Os logs do motor têm uma linha JSON por evento, com `ts`, `level`, `operation` e `programa`. Eles incluem pads e caps descobertos, cada entrada do mapa aplicada, backend da matriz, compensação AAC, EOS, erros e os contadores finais de frames e buffers por PID. O motor registra os cinco primeiros PTS na entrada e na saída do `x264enc`; qualquer delta diferente do período nominal por mais de 1 ms gera `WARN` com `operation=pts_irregular`. Um PID mapeado que não aparecer em 5 segundos após o primeiro pad é erro. Sem buffers de entrada por 3000 ms, o motor envia EOS e aguarda o mux fechar o arquivo; SIGINT e SIGTERM seguem o mesmo caminho.

Antes do `x264enc`, um capsfilter fixa explicitamente I420, 1920×1080, BT.709 e a cadência do formato. Em 1080i, ele também preserva `interlace-mode=interleaved` e `field-order=top-field-first`; o encoder usa `interlaced=true`. A inserção de VUI fica habilitada explicitamente para que o timing venha dessas caps.

`--saida-srt srt://HOST:PORT?mode=caller` adiciona opcionalmente um segundo sink depois do mux, mantendo a gravação local.

## Marcador e precisão esperada

Há um marcador por segundo, a partir de 1 s. O emissor escolhe o primeiro frame da cadência cuja posição é igual ou posterior ao segundo inteiro, deixa todo o buffer I420 branco e soma um bip de 3000 Hz durante 40 ms somente no canal 1. O PTS desse frame é a referência comum: o primeiro sample do bip é calculado para o mesmo PTS, com quantização máxima de uma amostra a 48 kHz (20,8 µs).

Na origem, portanto, flash e bip começam no mesmo PTS nominal. O flash é quantizado à grade de vídeo (16,68 ms em 59,94p; 33,37 ms em 29,97 quadros/s entrelaçado), enquanto o detector de áudio trabalha em janelas de 1 ms. AAC, H.264, demux, decode e reencode podem acrescentar atrasos diferentes; é justamente esse desvio de ponta a ponta que `medir_sync.py` reporta. O critério é estrito: todos os marcadores devem formar pares e `|offset|` deve ser menor que um período de frame.

Cada geração AAC compensa seu próprio priming. Em vez de subtrair 21,333 ms do áudio e arriscar running-time negativo no começo do stream, `compensacao.py` aplica o offset positivo equivalente ao pad `src` do vídeo imediatamente antes do mux. `Gst.Pad.set_offset` ajusta o running-time sem escrever no buffer e é confiável em pads de saída; assim, o conteúdo de vídeo é apresentado junto do conteúdo de áudio atrasado pelo encoder.

## Critérios de aceitação

- os PIDs `0x101..0x108` chegam e são mapeados explicitamente para os canais 1..16;
- o arquivo final contém oito faixas AAC estéreo, preservando identidade, ordem e nível dos 16 tons, sem soma indevida;
- vídeo no PID `0x100`, com 1920×1080, cadência, ordem de campos e sinalização BT.709/faixa limitada esperadas para o formato;
- todos os flashes e bips são detectados e pareados, com offset absoluto menor que um frame;
- emissor e motor terminam com EOS limpo e todas as verificações retornam código zero.

Os códigos de saída de `medir_sync.py` seguem o analisador: `0` para aprovação, `1` para mídia fora do critério e `2` para erro de uso, leitura ou decodificação.

## Limitações

- vídeo é codificado por x264 em CPU com preset `ultrafast`; o ponto de troca do encoder está isolado para a futura repetição com NVENC;
- emissor e receptor rodam na mesma máquina e a prova não injeta perda, jitter ou reconexão SRT;
- não há medição de drift entre relógios independentes, pois os dois containers compartilham o relógio do host;
- a configuração de `audiomixmatrix.matrix` depende do comportamento do binding PyGObject da imagem e só pode ser confirmada no teste Docker; o fallback é parte observável da prova.
