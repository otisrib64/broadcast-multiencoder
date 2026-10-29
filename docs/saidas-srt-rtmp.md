# Saídas: SRT e RTMP

## SRT

O SRT é **só o transporte**. O conteúdo é MPEG-TS, e a organização do áudio depende do receptor:

| Formato | Como | Compatibilidade esperada |
|---|---|---|
| **8 PIDs AAC estéreo** (padrão proposto) | PID k = canais (2k−1, 2k) | Ampla (ffmpeg, vMix, MediaMTX). Ordem de PIDs fixa e documentada [E] |
| 2 PIDs AAC de 8 canais | layout 7.1 "emprestado" | Arriscado: receptores interpretam como surround e podem fazer downmix [E] |
| PCM SMPTE 302M | até 8 canais por PID, 4×4 ou 2×8 | Sem perdas; suporte limitado em receptores de software [A] |
| Opus multicanal (mapping family 255) | canais sem layout | Pouco suporte em receptores broadcast [A] |

Cada PID recebe um descritor de idioma/nome (ISO 639) quando configurado, para o receptor identificar as faixas. Parâmetros SRT por destino: modo (caller/listener), latência, passphrase/pbkeylen (vindos de segredo), streamid.

## RTMP

- FLV clássico: **um** fluxo de áudio AAC estéreo por destino. Não se presume suporte a multitrack/Enhanced RTMP.
- Chave de transmissão só no `.env`/secret; nunca no YAML, em log ou na API.

## Recuperação

Estados por destino: `parado → conectando → transmitindo → reconectando(n) → falhou`. Backoff exponencial com jitter (1 s → máx. 30 s) e limite opcional de tentativas. A falha de um destino não interrompe os outros (veja [arquitetura](arquitetura.md)).
