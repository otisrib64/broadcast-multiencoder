# PoC 01 — fonte sintética de 16 canais

Esta prova valida a preservação da identidade de 16 canais de áudio discretos durante a geração de uma referência sem perdas e sua conversão para o transporte H1. Cada canal contém um tom exclusivo, sem semântica de surround e sem downmix. O analisador usa FFT para encontrar troca, soma indevida, perda, ganho incorreto e vazamento entre canais.

## Artefatos gerados

Para cada formato, o gerador cria:

- `out/ref_16ch_<formato>.mkv`: H.264 e uma faixa PCM S24LE com 16 canais;
- `out/ts_8x2_<formato>.ts`: H.264 e oito faixas AAC estéreo de 192 kbit/s, com os pares 1–2, 3–4, …, 15–16;
- `out/expected_ref.json` e `out/expected_ts.json`: topologias e níveis esperados pelo analisador.

As frequências, o nível de −20 dBFS e os dois arquivos de expectativa vêm de `canais.py`. O vídeo progressivo é 1080p59,94. O vídeo entrelaçado recebe quadros progressivos a 60000/1001, aplica o padrão de campos 1:1 e produz 1080i59,94 a 30000/1001 quadros por segundo, top-field-first. `colorimetry=bt709` sinaliza a faixa limitada usada pelo perfil BT.709.

## Como executar

Na raiz do repositório, construa a imagem:

```bash
docker build \
  -f docker/Dockerfile.engine \
  -t broadcast-multiencoder:dev \
  --build-arg GIT_REVISION="$(git rev-parse HEAD)" \
  .
```

Crie o diretório de saída e gere a versão progressiva:

```bash
mkdir -p out
docker run --rm \
  -v "$PWD/out:/app/out" \
  broadcast-multiencoder:dev \
  poc/01-sintetica/gerar.sh --formato p
```

Para 1080i59,94 ou outra duração:

```bash
docker run --rm \
  -v "$PWD/out:/app/out" \
  broadcast-multiencoder:dev \
  poc/01-sintetica/gerar.sh --formato i --duracao 10
```

O gerador imprime integralmente cada pipeline e termina com código diferente de zero se o `gst-launch-1.0` falhar. Ele sempre gera a referência e o TS do formato escolhido.

Analise o TS:

```bash
docker run --rm \
  -v "$PWD/out:/app/out" \
  broadcast-multiencoder:dev \
  python3 poc/tools/analisar_canais.py \
    out/ts_8x2_p.ts out/expected_ts.json \
    --json out/analise_ts_p.json
```

Analise também a referência:

```bash
docker run --rm \
  -v "$PWD/out:/app/out" \
  broadcast-multiencoder:dev \
  python3 poc/tools/analisar_canais.py \
    out/ref_16ch_p.mkv out/expected_ref.json
```

O código de saída é `0` quando todos os canais passam, `1` quando a mídia não atende aos critérios e `2` para erro de uso, leitura ou decodificação. `--tolerancia-db` substitui a tolerância de ganho; sem essa opção, o limite é ±0,5 dB para PCM e ±1,0 dB para AAC. `--vazamento-db` tem padrão −60 dBFS.

## Critérios de aceitação

- a referência contém uma faixa PCM com 16 canais; o TS contém oito faixas AAC com dois canais cada;
- os 16 tons esperados aparecem nos canais e pares definidos pelos arquivos `expected_*.json`;
- cada tom esperado fica dentro da tolerância de ganho do codec;
- qualquer uma das outras 15 frequências fica abaixo de −60 dBFS em cada canal;
- o analisador não relata troca, soma indevida, perda ou ganho fora da tolerância;
- as duas análises terminam com código `0`.

## Inspeção com ffprobe

Confira a topologia de vídeo, a cadência, a ordem de campos e a sinalização de cor:

```bash
ffprobe -v error -select_streams v:0 \
  -show_entries stream=codec_name,width,height,r_frame_rate,avg_frame_rate,field_order,color_range,color_space,color_transfer,color_primaries \
  -of default=noprint_wrappers=1 \
  out/ts_8x2_p.ts
```

Para `p`, os valores esperados são `60000/1001`, `field_order=progressive`, `color_range=tv` e BT.709 nos campos de cor. Para `i`, execute o mesmo comando sobre `out/ts_8x2_i.ts`; espere `30000/1001` e ordem de campos superior primeiro, normalmente exibida pelo ffprobe como `field_order=tt`.

Confira os PIDs e as faixas de áudio do TS:

```bash
ffprobe -v error -select_streams a \
  -show_entries stream=index,id,codec_name,channels,sample_rate,bit_rate \
  -of compact=p=0:nk=0 \
  out/ts_8x2_p.ts
```

São esperadas oito linhas AAC, cada uma com dois canais a 48 kHz. O gerador solicita os PIDs `0x101` a `0x108`; o vídeo usa `0x100`.

Confira a faixa PCM da referência:

```bash
ffprobe -v error -select_streams a \
  -show_entries stream=index,codec_name,channels,sample_rate \
  -of default=noprint_wrappers=1 \
  out/ref_16ch_p.mkv
```

O resultado esperado é uma faixa `pcm_s24le`, com 16 canais a 48 kHz.

## Limitações

- esta prova usa x264 em CPU; o ponto de troca para `nvh264enc` está isolado na variável `VIDEO_ENCODER` de `gerar.sh`;
- ainda não existe marcador dedicado para medir sincronismo A/V;
- o `matroskamux` anuncia suporte a PCM intercalado com mais de 16 canais, mas o uso de 16 canais discretos com `channel-mask=0` ainda precisa ser confirmado pelo build da imagem e pelo `ffprobe` acima;
- a duração de áudio é arredondada ao próximo buffer de 10 ms para acompanhar a duração fracionária do vídeo 60000/1001.
