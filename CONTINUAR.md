# CONTINUAR (perf/input-path)
Bancada: /tmp/claude-1000/s/171950663783/scratchpad/entrada (medir.py, pix.sh, atraso.py, suite.sh), sempre com flock medicao.lock.
Feito: m1 seletor sem cópia; m2 quadro fica na GPU; m3 a placa espera o decoder; m4 escala na GPU; m5 desentrelaça na GPU;
m6 filas separadas (a m3 deixava um encoder lotado segurar o decoder, visto com 5 programas).
Com m6 (e5f6003 = engine-final), 3 rodadas alternadas, caminho da imagem em % de núcleo:
1080p 1 destino 22,5 -> 3,4; 4 destinos 23,8 -> 3,3; 720p 61,1 -> 3,3; 1080+720 61,6 -> 5,1; 1080i 25,7 -> 2,9; H.265 27,3 -> 3,6; openh264 76,9 -> 75,9.
Com m6 também passaram: pixels (0 diferenças em 4 casos), suíte e2e nvenc 39/39, x264 3/3, 20 reconexões, 4 programas, plano B sem kernels,
workspace (test, fmt, clippy) e Python (201).
Atraso, 22 rodadas por motor: média 486,0 -> 487,5 ms (IC95 da diferença -6,0 a +8,8). openh264 sem GPU 7/7.
Falta: nada medido pendente; decisões do dono no relatório (imagem Docker com GPU não testada).
