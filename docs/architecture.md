# Architecture

The pre-commit hook writes this file from the module graph.

```mermaid
flowchart LR
    subgraph adapters
        crate_adapters_files[files]
        crate_adapters_ha[ha]
        crate_adapters_mqtt[mqtt]
        crate_adapters_onnx[onnx]
        crate_adapters_open_meteo[open_meteo]
        crate_adapters_openai[openai]
        crate_adapters_plex[plex]
        crate_adapters_process[process]
        crate_adapters_runpod[runpod]
        crate_adapters_settings[settings]
        crate_adapters_sherpa[sherpa]
        crate_adapters_sqlite[sqlite]
        crate_adapters_supertonic[supertonic]
        crate_adapters_web[web]
        crate_adapters_wyoming[wyoming]
    end
    subgraph app
        crate_app_background[background]
        crate_app_clips[clips]
        crate_app_conversation[conversation]
        crate_app_mute[mute]
        crate_app_plugins[plugins]
        crate_app_review[review]
        crate_app_speech[speech]
        crate_app_timers[timers]
        crate_app_training[training]
    end
    subgraph domain
        crate_domain_catalog[catalog]
        crate_domain_contracts[contracts]
        crate_domain_decide[decide]
        crate_domain_dialog[dialog]
        crate_domain_feedback[feedback]
        crate_domain_habits[habits]
        crate_domain_intent[intent]
        crate_domain_learn[learn]
        crate_domain_model[model]
        crate_domain_mute[mute]
        crate_domain_responses[responses]
        crate_domain_select[select]
        crate_domain_speaker[speaker]
        crate_domain_speech[speech]
        crate_domain_state[state]
        crate_domain_state_cache[state_cache]
        crate_domain_timers[timers]
        crate_domain_training[training]
    end
    subgraph ports
        crate_ports[ports]
    end
    subgraph root
        crate[crate]
    end
    subgraph testing
        crate_testing_e2e[e2e]
        crate_testing_fakes[fakes]
    end
    crate --> crate
    crate --> crate_adapters_files
    crate --> crate_adapters_ha
    crate --> crate_adapters_onnx
    crate --> crate_adapters_open_meteo
    crate --> crate_adapters_openai
    crate --> crate_adapters_plex
    crate --> crate_adapters_process
    crate --> crate_adapters_runpod
    crate --> crate_adapters_sherpa
    crate --> crate_adapters_sqlite
    crate --> crate_adapters_supertonic
    crate --> crate_app_background
    crate --> crate_app_clips
    crate --> crate_app_conversation
    crate --> crate_app_mute
    crate --> crate_app_plugins
    crate --> crate_app_review
    crate --> crate_app_speech
    crate --> crate_app_timers
    crate --> crate_app_training
    crate --> crate_domain_catalog
    crate --> crate_domain_habits
    crate --> crate_domain_learn
    crate --> crate_domain_model
    crate --> crate_domain_responses
    crate --> crate_domain_speaker
    crate --> crate_domain_speech
    crate --> crate_domain_state
    crate --> crate_domain_state_cache
    crate --> crate_domain_timers
    crate --> crate_domain_training
    crate --> crate_ports
    crate --> crate_testing_fakes
    crate_adapters_files --> crate_adapters_files
    crate_adapters_files --> crate_domain_learn
    crate_adapters_files --> crate_ports
    crate_adapters_ha --> crate
    crate_adapters_ha --> crate_adapters_ha
    crate_adapters_ha --> crate_domain_state
    crate_adapters_ha --> crate_ports
    crate_adapters_mqtt --> crate_ports
    crate_adapters_onnx --> crate
    crate_adapters_onnx --> crate_adapters_onnx
    crate_adapters_onnx --> crate_domain_model
    crate_adapters_onnx --> crate_ports
    crate_adapters_open_meteo --> crate
    crate_adapters_open_meteo --> crate_adapters_open_meteo
    crate_adapters_open_meteo --> crate_domain_state
    crate_adapters_open_meteo --> crate_ports
    crate_adapters_openai --> crate
    crate_adapters_openai --> crate_adapters_openai
    crate_adapters_openai --> crate_domain_catalog
    crate_adapters_openai --> crate_domain_decide
    crate_adapters_openai --> crate_domain_learn
    crate_adapters_openai --> crate_domain_speech
    crate_adapters_openai --> crate_domain_state
    crate_adapters_openai --> crate_ports
    crate_adapters_plex --> crate
    crate_adapters_plex --> crate_adapters_plex
    crate_adapters_plex --> crate_domain_state
    crate_adapters_plex --> crate_ports
    crate_adapters_process --> crate
    crate_adapters_process --> crate_adapters_process
    crate_adapters_process --> crate_domain_training
    crate_adapters_process --> crate_ports
    crate_adapters_runpod --> crate
    crate_adapters_runpod --> crate_adapters_runpod
    crate_adapters_runpod --> crate_domain_training
    crate_adapters_runpod --> crate_ports
    crate_adapters_settings --> crate_ports
    crate_adapters_sherpa --> crate
    crate_adapters_sherpa --> crate_adapters_sherpa
    crate_adapters_sherpa --> crate_domain_speech
    crate_adapters_sherpa --> crate_domain_state
    crate_adapters_sherpa --> crate_ports
    crate_adapters_sqlite --> crate
    crate_adapters_sqlite --> crate_adapters_sqlite
    crate_adapters_sqlite --> crate_domain_feedback
    crate_adapters_sqlite --> crate_domain_mute
    crate_adapters_sqlite --> crate_domain_speaker
    crate_adapters_sqlite --> crate_domain_speech
    crate_adapters_sqlite --> crate_domain_state
    crate_adapters_sqlite --> crate_domain_timers
    crate_adapters_sqlite --> crate_ports
    crate_adapters_supertonic --> crate
    crate_adapters_supertonic --> crate_adapters_supertonic
    crate_adapters_supertonic --> crate_domain_speech
    crate_adapters_supertonic --> crate_ports
    crate_adapters_web --> crate_domain_feedback
    crate_adapters_web --> crate_domain_learn
    crate_adapters_web --> crate_domain_speech
    crate_adapters_web --> crate_domain_state
    crate_adapters_web --> crate_ports
    crate_adapters_wyoming --> crate_domain_speech
    crate_adapters_wyoming --> crate_ports
    crate_app_background --> crate
    crate_app_background --> crate_app_background
    crate_app_background --> crate_app_conversation
    crate_app_background --> crate_app_speech
    crate_app_background --> crate_domain_catalog
    crate_app_background --> crate_domain_decide
    crate_app_background --> crate_domain_feedback
    crate_app_background --> crate_domain_habits
    crate_app_background --> crate_domain_learn
    crate_app_background --> crate_domain_responses
    crate_app_background --> crate_domain_speech
    crate_app_background --> crate_domain_state
    crate_app_background --> crate_domain_state_cache
    crate_app_background --> crate_domain_timers
    crate_app_background --> crate_ports
    crate_app_clips --> crate_app_clips
    crate_app_clips --> crate_domain_dialog
    crate_app_clips --> crate_domain_speaker
    crate_app_clips --> crate_domain_speech
    crate_app_clips --> crate_domain_state
    crate_app_clips --> crate_domain_state_cache
    crate_app_clips --> crate_ports
    crate_app_conversation --> crate
    crate_app_conversation --> crate_app_background
    crate_app_conversation --> crate_app_clips
    crate_app_conversation --> crate_app_conversation
    crate_app_conversation --> crate_app_mute
    crate_app_conversation --> crate_app_plugins
    crate_app_conversation --> crate_app_speech
    crate_app_conversation --> crate_app_timers
    crate_app_conversation --> crate_app_training
    crate_app_conversation --> crate_domain_catalog
    crate_app_conversation --> crate_domain_decide
    crate_app_conversation --> crate_domain_dialog
    crate_app_conversation --> crate_domain_feedback
    crate_app_conversation --> crate_domain_intent
    crate_app_conversation --> crate_domain_model
    crate_app_conversation --> crate_domain_mute
    crate_app_conversation --> crate_domain_responses
    crate_app_conversation --> crate_domain_select
    crate_app_conversation --> crate_domain_speaker
    crate_app_conversation --> crate_domain_speech
    crate_app_conversation --> crate_domain_state
    crate_app_conversation --> crate_domain_state_cache
    crate_app_conversation --> crate_domain_timers
    crate_app_conversation --> crate_domain_training
    crate_app_conversation --> crate_ports
    crate_app_mute --> crate_app_mute
    crate_app_mute --> crate_domain_decide
    crate_app_mute --> crate_domain_mute
    crate_app_mute --> crate_domain_responses
    crate_app_mute --> crate_domain_state
    crate_app_mute --> crate_domain_state_cache
    crate_app_mute --> crate_ports
    crate_app_plugins --> crate
    crate_app_plugins --> crate_app_plugins
    crate_app_plugins --> crate_domain_decide
    crate_app_plugins --> crate_domain_state
    crate_app_plugins --> crate_ports
    crate_app_review --> crate_app_background
    crate_app_review --> crate_app_conversation
    crate_app_review --> crate_app_review
    crate_app_review --> crate_domain_catalog
    crate_app_review --> crate_domain_feedback
    crate_app_review --> crate_domain_learn
    crate_app_review --> crate_domain_speaker
    crate_app_review --> crate_domain_speech
    crate_app_review --> crate_domain_state
    crate_app_review --> crate_ports
    crate_app_speech --> crate_app_conversation
    crate_app_speech --> crate_app_speech
    crate_app_speech --> crate_app_timers
    crate_app_speech --> crate_domain_catalog
    crate_app_speech --> crate_domain_dialog
    crate_app_speech --> crate_domain_intent
    crate_app_speech --> crate_domain_responses
    crate_app_speech --> crate_domain_speech
    crate_app_speech --> crate_domain_training
    crate_app_speech --> crate_ports
    crate_app_timers --> crate_app_timers
    crate_app_timers --> crate_domain_decide
    crate_app_timers --> crate_domain_responses
    crate_app_timers --> crate_domain_state
    crate_app_timers --> crate_domain_state_cache
    crate_app_timers --> crate_domain_timers
    crate_app_timers --> crate_ports
    crate_app_training --> crate
    crate_app_training --> crate_app_background
    crate_app_training --> crate_app_mute
    crate_app_training --> crate_app_training
    crate_app_training --> crate_domain_catalog
    crate_app_training --> crate_domain_feedback
    crate_app_training --> crate_domain_intent
    crate_app_training --> crate_domain_learn
    crate_app_training --> crate_domain_state
    crate_app_training --> crate_domain_state_cache
    crate_app_training --> crate_domain_training
    crate_app_training --> crate_ports
    crate_domain_catalog --> crate_domain_catalog
    crate_domain_catalog --> crate_domain_contracts
    crate_domain_catalog --> crate_domain_intent
    crate_domain_catalog --> crate_domain_timers
    crate_domain_contracts --> crate_domain_catalog
    crate_domain_contracts --> crate_domain_decide
    crate_domain_contracts --> crate_domain_dialog
    crate_domain_contracts --> crate_domain_feedback
    crate_domain_contracts --> crate_domain_habits
    crate_domain_contracts --> crate_domain_intent
    crate_domain_contracts --> crate_domain_learn
    crate_domain_contracts --> crate_domain_mute
    crate_domain_contracts --> crate_domain_responses
    crate_domain_contracts --> crate_domain_speaker
    crate_domain_contracts --> crate_domain_state
    crate_domain_contracts --> crate_domain_state_cache
    crate_domain_contracts --> crate_domain_timers
    crate_domain_contracts --> crate_domain_training
    crate_domain_decide --> crate_domain_catalog
    crate_domain_decide --> crate_domain_contracts
    crate_domain_decide --> crate_domain_dialog
    crate_domain_decide --> crate_domain_intent
    crate_domain_decide --> crate_domain_model
    crate_domain_decide --> crate_domain_mute
    crate_domain_decide --> crate_domain_responses
    crate_domain_decide --> crate_domain_select
    crate_domain_decide --> crate_domain_state
    crate_domain_decide --> crate_domain_state_cache
    crate_domain_decide --> crate_domain_timers
    crate_domain_dialog --> crate_domain_contracts
    crate_domain_dialog --> crate_domain_dialog
    crate_domain_dialog --> crate_domain_intent
    crate_domain_dialog --> crate_domain_model
    crate_domain_dialog --> crate_domain_select
    crate_domain_feedback --> crate_domain_speaker
    crate_domain_feedback --> crate_domain_state
    crate_domain_habits --> crate_domain_contracts
    crate_domain_habits --> crate_domain_habits
    crate_domain_intent --> crate_domain_contracts
    crate_domain_intent --> crate_domain_intent
    crate_domain_intent --> crate_domain_training
    crate_domain_learn --> crate_domain_catalog
    crate_domain_learn --> crate_domain_contracts
    crate_domain_learn --> crate_domain_habits
    crate_domain_learn --> crate_domain_intent
    crate_domain_learn --> crate_domain_responses
    crate_domain_model --> crate_domain_contracts
    crate_domain_model --> crate_domain_intent
    crate_domain_mute --> crate_domain_contracts
    crate_domain_mute --> crate_domain_decide
    crate_domain_mute --> crate_domain_responses
    crate_domain_mute --> crate_domain_state
    crate_domain_mute --> crate_domain_state_cache
    crate_domain_mute --> crate_domain_timers
    crate_domain_responses --> crate_domain_catalog
    crate_domain_responses --> crate_domain_contracts
    crate_domain_responses --> crate_domain_intent
    crate_domain_responses --> crate_domain_timers
    crate_domain_select --> crate_domain_catalog
    crate_domain_select --> crate_domain_contracts
    crate_domain_select --> crate_domain_intent
    crate_domain_select --> crate_domain_state
    crate_domain_select --> crate_domain_state_cache
    crate_domain_select --> crate_testing_fakes
    crate_domain_speaker --> crate_domain_contracts
    crate_domain_speaker --> crate_domain_state
    crate_domain_speaker --> crate_domain_state_cache
    crate_domain_speech --> crate_domain_catalog
    crate_domain_speech --> crate_domain_contracts
    crate_domain_speech --> crate_domain_intent
    crate_domain_speech --> crate_domain_select
    crate_domain_speech --> crate_domain_state
    crate_domain_speech --> crate_domain_state_cache
    crate_domain_state_cache --> crate_domain_contracts
    crate_domain_state_cache --> crate_domain_select
    crate_domain_state_cache --> crate_domain_state
    crate_domain_state_cache --> crate_domain_state_cache
    crate_domain_timers --> crate_domain_contracts
    crate_domain_timers --> crate_domain_decide
    crate_domain_timers --> crate_domain_dialog
    crate_domain_timers --> crate_domain_intent
    crate_domain_timers --> crate_domain_model
    crate_domain_timers --> crate_domain_responses
    crate_domain_timers --> crate_domain_select
    crate_domain_timers --> crate_domain_speaker
    crate_domain_timers --> crate_domain_state
    crate_domain_timers --> crate_domain_state_cache
    crate_domain_timers --> crate_domain_timers
    crate_domain_training --> crate_domain_catalog
    crate_domain_training --> crate_domain_contracts
    crate_domain_training --> crate_domain_feedback
    crate_domain_training --> crate_domain_intent
    crate_domain_training --> crate_domain_learn
    crate_domain_training --> crate_domain_model
    crate_ports --> crate
    crate_ports --> crate_domain_decide
    crate_ports --> crate_domain_feedback
    crate_ports --> crate_domain_learn
    crate_ports --> crate_domain_model
    crate_ports --> crate_domain_mute
    crate_ports --> crate_domain_speaker
    crate_ports --> crate_domain_speech
    crate_ports --> crate_domain_state
    crate_ports --> crate_domain_timers
    crate_ports --> crate_domain_training
```
