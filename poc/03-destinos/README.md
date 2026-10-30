# Prova 03: um encode compartilhado por vários destinos (etapa 5)

`multidestino.py` recebe o programa por SRT, codifica **uma vez** o vídeo (`x264enc`) e o par estéreo do mix comum (`avenc_aac`, PID 0x101 = canais 1–2 por padrão, com compensação do priming) e distribui por `tee` a N destinos. Cada destino é um bin próprio: `queue` limitada (2 s, `leaky=downstream`) → parser (reempacota para o formato do mux) → `flvmux`/`mpegtsmux` → `rtmp2sink`/`srtsink`/`filesink`.

## Rodar

```bash
docker build -f docker/Dockerfile.engine -t broadcast-multiencoder:dev .
bash poc/03-destinos/rodar_etapa5.sh --formato p   # ou i
```

O runner sobe um MediaMTX (que grava em MPEG-TS cada caminho recebido), o motor com 3 destinos (`live/dest_a` e `live/dest_b` por RTMP, `live/dest_c` por SRT) e o emissor de teste. Depois, para cada gravação, confere:

- identidade do estéreo (`analisar_canais.py`): canais 1 e 2 com os tons certos, sem vazamento;
- sync A/V (`medir_sync.py`): |offset| < 1 frame;
- cadência (`verificar_cadencia.py`): VUI + desvio dos PTS (1 ms no SRT; 2 ms no RTMP, porque o FLV tem timestamps em ms inteiros);
- **um único encode** (`comparar_video.py`): hash de cada pacote de vídeo; os destinos devem ter os mesmos pacotes.

## Limitações

- x264 em CPU; NVENC pendente de hardware.
- Ainda **sem isolamento de falha**: um erro em qualquer destino encerra o pipeline inteiro (é a etapa 6).
