# CI e assegnazione dei lavori: zapfast

Verifica iniziale: 23 novembre 2026. Questa policy descrive assegnazioni e stato effettivo; non abilita da sola alcun servizio.

## Profilo e provider

Fork pubblico Rust/egui multipiattaforma con CI, packaging e policy ereditate dal progetto upstream.

- **Attivo:** Workflow GitHub presenti, ma nessuna esecuzione osservata nel fork al momento dell'audit.
- **Assegnazione prevista:** GitHub Actions standard se e quando vengono attivati sul fork; nessuna migrazione ad Azure e nessuna attivazione implicita di pubblicazioni.

## Comandi e confini

- Per modifiche al codice usare le suite complete documentate in `AGENTS.md`, con toolchain e dipendenze GUI della piattaforma.
- Per sole modifiche alla policy CI verificare i diff e i controlli di policy pertinenti, senza ricompilare tutte le piattaforme.

## Decisioni operative

- La CI upstream riduce già la matrice sulle PR, ignora le sole modifiche Markdown e usa cache separate; la verifica `policy` resta distinta.
- Una build Windows fredda è documentata vicino a 60 minuti: il limite Azure gratuito per job è un'ulteriore ragione per mantenere GitHub.
- I riferimenti upstream nei workflow non sono un'autorizzazione a pubblicare nei suoi canali. Verificare destinazioni, secrets e variabili prima di attivare release, packaging, siti o automazioni nel fork.
- Non rimuovere Linux o macOS per una generica ottimizzazione: la compatibilità multipiattaforma è una scelta di prodotto già esplicita.

## Ripartizione tra agenti

L'agente prodotto lavora sul fork `daviidevvvv/zapfast` preservando le istruzioni upstream. L'orchestratore gestisce solo l'allocazione CI del fork; non invia cambiamenti o release a upstream.

## Regole condivise

- GitHub rimane la fonte del codice. Le quote private sono condivise per account GitHub e per organizzazione Azure DevOps, non per repository.
- Assegnare ogni build pesante a un solo provider per commit. Usare cache e artefatti già validi; evitare rilanci equivalenti e compilazioni release per documentazione.
- Non abilitare runner a pagamento, aumento di budget o fallback automatico verso un altro provider. Se una quota è esaurita, completare i controlli locali disponibili e riferire ciò che resta da eseguire.
- Le modifiche alla sola CI/policy richiedono le verifiche pertinenti a quei file; le suite di prodotto restano obbligatorie quando il codice interessato cambia.
- Prima di modificare file usati da un altro agente leggere stato e diff correnti; preservare il suo lavoro e rendere esplicita la parte di cui si assume la responsabilità.

## Prossimo passaggio

Nessun run o nuova infrastruttura richiesto dalla presente policy. Quando serve una build del fork, verificare prima configurazione e destinazioni dei workflow esistenti.
