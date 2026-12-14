<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/logo-dark.svg">
    <img src="docs/logo.svg" width="360" alt="Volna">
  </picture>
</p>

<p align="center">
  <a href="https://github.com/Sanceilaks/volna/releases/latest"><img src="https://img.shields.io/github/v/release/Sanceilaks/volna" alt="Последний релиз"></a>
  <a href="https://github.com/Sanceilaks/volna/actions/workflows/ci.yml"><img src="https://github.com/Sanceilaks/volna/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <img src="https://img.shields.io/badge/rust-blazingly%20fast%E2%84%A2-orange?logo=rust" alt="Blazingly fast">
  <img src="https://img.shields.io/badge/unsafe-forbidden-success" alt="unsafe forbidden">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-WTFPL-lightgrey" alt="WTFPL"></a>
  <a href="https://github.com/Sanceilaks/made-in-russia-badge"><img src="https://raw.githubusercontent.com/Sanceilaks/made-in-russia-badge/main/badges/signal.svg" alt="Made in Russia"></a>
</p>

<p align="center">
  <a href="README.md">English</a> · <b>Русский</b>
</p>

<h3 align="center">Кинул ссылку. Получил музыку. Без пайпов.</h3>

<p align="center">
  Blazingly fast™ и memory-safe музыкальный шлюз, написанный, разумеется, на Rust.<br>
  Яндекс Музыка, SoundCloud, YouTube и Spotify за одним HTTP API.
</p>

<p align="center">
  <a href="#-зачем-это-всё">Зачем</a> ·
  <a href="#-возможности">Возможности</a> ·
  <a href="#-быстрый-старт">Быстрый старт</a> ·
  <a href="#-источники">Источники</a> ·
  <a href="#-final-fantasy">Final Fantasy</a> ·
  <a href="#-настройка">Настройка</a> ·
  <a href="docs/api.md">Справочник API</a>
</p>

## 🤔 Зачем это всё

Затем, что достать один трек для своего приложения не должно выглядеть так:

```python
# запускаем программу на Python, нянчимся с её stdout и надеемся на лучшее
proc = subprocess.Popen(["yt-dlp", "-o", "-", url], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
# а теперь вычитывай stderr, выковыривай ошибки из текста, следи за таймаутами,
# добивай зомби-процессы и сам перекладывай байты куда надо
```

Это должно выглядеть так:

```sh
curl -o track 'http://127.0.0.1:8080/?url=https://soundcloud.com/artist/track'
```

yt-dlp отличная консольная утилита. Просто это не сервис. А Volna сервис: долгоживущий сервер с пулом соединений, нормальными HTTP-статусами, машиночитаемыми ошибками и потоком, который можно читать напрямую.

## ✨ Возможности

### 🚀 Blazingly fast™
Не нужно поднимать интерпретатор и запускать процесс на каждый запрос. Асинхронный Rust на Tokio, переиспользуемые соединения и опциональный кеш метаданных в Redis.

### 🦀 Memory safe
`unsafe` запрещён во всех собственных крейтах Volna. Не «не рекомендуется»: компилятор просто откажется это собирать.

### 🎧 Четыре источника, один API
Яндекс Музыка, SoundCloud, YouTube и Spotify. Те же эндпоинты, тот же JSON, те же ошибки. Твоему коду всё равно, откуда ссылка.

### 🎚️ Выбор формата
Попроси `m4a`, `mp3` или `flac`, и Volna возьмёт подходящий поток, если он есть у источника. Перекодирования нет: что отдал источник, то ты и получил.

### 🔌 Один сервер, три диалекта
| Кто ты | Чем пользуешься |
| --- | --- |
| Пишешь своё приложение | REST API на `/api/v1` |
| У тебя клиент Lavalink v4 | Загрузка и декодирование треков на `/v4` |
| Переезжаешь с [ydls](https://github.com/wader/ydls#endpoints) | Те же URL для скачивания |

### 🌊 Поток, а не склад
Аудио течёт от источника к тебе по мере чтения, с backpressure. На диске ничего не копится, а если ты отключился, Volna перестаёт качать.

### 🔐 Параноик насчёт токена
Токен используется только для того запроса, с которым пришёл. Не логируется, не сохраняется и не показывается серверу, который отдаёт аудио. Редиректы в неожиданные места отклоняются.

### 📦 Крошечный деплой
Один бинарник в slim-образе Docker без root, под amd64 и arm64. Без Python, без ffmpeg, без сайдкаров.

## ⚡ Быстрый старт

```sh
docker run --rm -p 127.0.0.1:8080:8080 ghcr.io/sanceilaks/volna:latest
```

Спроси, что за трек:

```sh
curl --get http://127.0.0.1:8080/api/v1/metadata \
  --data-urlencode 'url=https://soundcloud.com/artist/track'
```

```json
{
  "id": "20",
  "source": "soundcloud",
  "title": "Night Tide",
  "artist": "Harbor",
  "duration_ms": 185000,
  "artwork_url": null
}
```

Или сразу слушай:

```sh
curl -s 'http://127.0.0.1:8080/?url=https://soundcloud.com/artist/track' | mpv -
```

С YouTube всё так же, и можно попросить M4A:

```sh
curl -o track.m4a 'http://127.0.0.1:8080/m4a/https://www.youtube.com/watch?v=aqz-KE-bpKQ'
```

Со ссылками на треки Spotify тоже:

```sh
curl -o track 'http://127.0.0.1:8080/?url=https://open.spotify.com/track/<id>'
```

Для ссылок на Яндекс Музыку нужен твой токен в заголовке `X-Yandex-Music-Token`.

## 🎧 Источники

| Источник | Какие ссылки | Токен | Откуда аудио |
| --- | --- | --- | --- |
| Яндекс Музыка | Треки | Твой | Яндекс Музыка |
| SoundCloud | Треки | Не нужен | SoundCloud |
| YouTube | Публичные видео, включая `music.youtube.com` и `youtu.be` | Не нужен | YouTube, только звук |
| Spotify | Публичные треки | Не нужен | **YouTube**, поиск по названию и исполнителю |

Что стоит знать:

- **Звук для Spotify это подобранное совпадение, а не оригинал.** Метаданные берутся из Spotify, а звук из первого результата YouTube, который удалось открыть. Это может оказаться другая версия песни.
- **YouTube может отказать.** Он ограничивает воспроизведение по видео, региону или IP сервера. Стримы и видео, требующие входа в аккаунт, не поддерживаются.

Каждый источник это отдельный крейт за общим трейтом `Provider`, так что [добавить ещё один](CONTRIBUTING.md#add-a-provider) можно без переписывания сервера.

## 🚧 Чего пока нет

- Только одиночные треки: без поиска, альбомов и плейлистов.
- Нет перекодирования и перемотки.
- Это не полноценный сервер Lavalink: треки он загружает и декодирует, но в Discord не играет.

## 🔮 Final Fantasy

Не игра, а та, что из аджайла. Это то, к чему мы хотим прийти, а не то, что Volna умеет сегодня. Сроков нет.

- [ ] Авторизация
- [ ] Хранилище кредов для аккаунтов в источниках
- [ ] Шардинг
- [ ] Как можно больше сервисов
- [ ] Реэнкодинг, желательно zero-copy (насколько позволит физика)

## 🤝 PR-ы приветствуются

Бери любой пункт из списка выше или приходи со своей идеей. Сервис, очевидно, не идеальный, и если ты знаешь, как сделать что-то лучше, спорить мы не будем. Заводи issue или сразу кидай pull request: всё нужное есть в [CONTRIBUTING.md](CONTRIBUTING.md) (на английском).

## ⚙️ Настройка

| Переменная | По умолчанию | Что делает |
| --- | --- | --- |
| `VOLNA_BIND` | `127.0.0.1:8080`, в образе `0.0.0.0:8080` | Адрес, который слушает сервер |
| `VOLNA_REDIS_URL` | не задана | Кеширует успешные запросы метаданных |
| `VOLNA_METADATA_TTL_SECS` | `600` | Сколько живёт запись в кеше. При `0` Redis не используется |
| `RUST_LOG` | `info` | Фильтр логов. В Docker: `-e 'RUST_LOG=warn'` |

Redis не обязателен и кеширует только метаданные. Токены не сохраняются.

## 📚 Документация

На английском:

- [Справочник API](docs/api.md): эндпоинты, поддерживаемые ссылки, ошибки
- [Контрибьютинг](CONTRIBUTING.md): сборка, тесты, добавление источника

## Связанный проект

[Acoola Music Bot](https://github.com/Sanceilaks/acoola-music-bot) это музыкальный плагин для голосовых каналов Sharkord. Он умеет работать с YDLS-совместимыми серверами стриминга, настройка описана в его документации. Volna это отдельный проект, а не обязательная зависимость.

## 🙏 Благодарности

Для YouTube используется решатель скриптов плеера из [yt-dlp-ejs](https://github.com/yt-dlp/ejs) внутри встроенного движка QuickJS и один из клиентских профилей yt-dlp. Ругаемся мы на пайпы, а не на людей. См. [лицензии сторонних компонентов](THIRD_PARTY_NOTICES.md).

## 📄 Лицензия

[WTFPL v2](LICENSE). Делай что хочешь, блять.
