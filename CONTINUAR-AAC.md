# CONTINUAR-AAC (perf/aac-encode)

Patch no FFmpeg que a imagem já compila (`docker/ffmpeg/aac-avx2.patch`, LGPL-2.1+ com tabelas MIT), com AVX2 e saída idêntica em bits. O motor não muda.

- **A primeira versão (0dc83c5) derrubava o processo com som normal. Não use.** Corrigida em 905134b e 021c40a: nada além do fim da faixa é lido, o índice é limitado, buffers do mid/side maiores, NaN como no original, distorção antiga guardada à parte.
- Números com a correção: encode isolado 1,9x a 2,2x (3 rodadas); 32 destinos diferentes, 1 rodada: AAC 798 -> 516, programa 934 -> 668 (% de um núcleo). Medir de novo com a máquina livre.
- Baterias: k3 0/40, GStreamer 0/96, threads 3 x 1500, sem AVX2, ASan+UBSan, MemorySanitizer, f, L e c2 sem queda. Bytes diferentes só acima de +12 dB, por dois defeitos do original (aaccoder.c:165 e conversão sem limite em quant()); corrigidos os dois numa cópia do original, a saída é igual.
- Repetir: `bench/aac_identical.sh` (falha com o patch antigo). Scripts das baterias em `target/conserto/`; bibliotecas em `aac/rt-new/` (as defeituosas em `aac/rt-new-defeito/`).
- Falta: construir a imagem de produção inteira e rodar o gate e os testes e2e nela; medir em processador mais novo.
