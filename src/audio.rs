use anyhow::Result;
use candle_core::{Device, IndexOp, Tensor};
use candle_nn::{ops::softmax, VarBuilder};
use tokenizers::Tokenizer;
use candle_transformers::models::whisper::{audio, Config, model::Whisper};

use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

pub fn pcm_decode<P: AsRef<std::path::Path>>(path: P) -> anyhow::Result<(Vec<f32>, usize)> {
    let src = std::fs::File::open(path)?;
    let mss = MediaSourceStream::new(Box::new(src), Default::default());

    let mut hint = Hint::new();
    let meta_opts: MetadataOptions = Default::default();
    let fmt_opts: FormatOptions = Default::default();

    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &fmt_opts, &meta_opts)
        .map_err(|e| anyhow::anyhow!("unsupported format: {:?}", e))?;

    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
        .ok_or(anyhow::anyhow!("no supported audio tracks"))?;

    let dec_opts: DecoderOptions = Default::default();
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &dec_opts)
        .map_err(|e| anyhow::anyhow!("unsupported codec: {:?}", e))?;

    let track_id = track.id;
    let sample_rate = track.codec_params.sample_rate.unwrap_or(16000) as usize;

    let mut pcm_data = Vec::new();
    let mut sample_buffer = None;

    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(Error::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(Error::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(Error::DecodeError(e)) => {
                tracing::warn!("Decode error: {:?}, skipping", e);
                continue;
            }
            Err(_) => break, // EOF or other errors
        };

        if packet.track_id() != track_id {
            continue;
        }

        match decoder.decode(&packet) {
            Ok(audio_buf) => {
                if sample_buffer.is_none() {
                    let spec = *audio_buf.spec();
                    let duration = audio_buf.capacity() as u64;
                    sample_buffer = Some(SampleBuffer::<f32>::new(duration, spec));
                }

                if let Some(buf) = &mut sample_buffer {
                    let channels = audio_buf.spec().channels.count();
                    buf.copy_interleaved_ref(audio_buf);
                    
                    let samples = buf.samples();
                    
                    for chunk in samples.chunks_exact(channels) {
                        let mut sum = 0.0;
                        for s in chunk {
                            sum += *s;
                        }
                        pcm_data.push(sum / channels as f32);
                    }
                }
            }
            Err(Error::DecodeError(_)) => (),
            Err(_) => break,
        }
    }

    Ok((pcm_data, sample_rate))
}

pub async fn transcribe_audio(path: &std::path::Path) -> anyhow::Result<String> {
    let path_buf = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let api = hf_hub::api::sync::Api::new()?;
        let repo = api.repo(hf_hub::Repo::with_revision(
            "openai/whisper-tiny".to_string(),
            hf_hub::RepoType::Model,
            "main".to_string(),
        ));
        
        tracing::info!("Downloading/loading Whisper-tiny config...");
        let config_filename = repo.get("config.json")?;
        let tokenizer_filename = repo.get("tokenizer.json")?;
        let weights_filename = repo.get("model.safetensors")?;
        
        let config: Config = serde_json::from_str(&std::fs::read_to_string(config_filename)?)?;
        let tokenizer = Tokenizer::from_file(tokenizer_filename).map_err(|e| anyhow::anyhow!(e))?;
        
        let device = Device::Cpu;
        let vb = unsafe { VarBuilder::from_mmaped_safetensors(&[weights_filename], candle_core::DType::F32, &device)? };
        let mut model = Whisper::load(&vb, config.clone())?;

        tracing::info!("Downloading/loading mel filters...");
        let mel_repo = api.repo(hf_hub::Repo::with_revision(
            "lmz/candle-whisper".to_string(),
            hf_hub::RepoType::Space,
            "main".to_string(),
        ));
        let mel_filters_filename = mel_repo.get("mel_filters.safetensors")?;
        
        let mut mel_filters = std::collections::HashMap::new();
        let saved_tensors = candle_core::safetensors::load(mel_filters_filename, &device)?;
        for (k, v) in saved_tensors {
            mel_filters.insert(k, v);
        }

        let mel_bytes = match mel_filters.get("mel_80") {
            Some(tensor) => tensor.flatten_all()?.to_vec1::<f32>()?,
            None => anyhow::bail!("mel_80 filter not found"),
        };

        tracing::info!("Decoding audio: {:?}", path_buf);
        let (mut pcm_data, sample_rate) = pcm_decode(&path_buf)?;
        
        if sample_rate != 16000 {
            let ratio = 16000.0 / sample_rate as f32;
            let new_len = (pcm_data.len() as f32 * ratio) as usize;
            let mut new_data = Vec::with_capacity(new_len);
            for i in 0..new_len {
                let src_idx = i as f32 / ratio;
                let idx_floor = src_idx.floor() as usize;
                let idx_ceil = (idx_floor + 1).min(pcm_data.len() - 1);
                let weight = src_idx - idx_floor as f32;
                let val = pcm_data[idx_floor] * (1.0 - weight) + pcm_data[idx_ceil] * weight;
                new_data.push(val);
            }
            pcm_data = new_data;
        }

        tracing::info!("Audio processed to {} PCM samples. Running model...", pcm_data.len());
        
        let mel = audio::pcm_to_mel(&config, &pcm_data, &mel_bytes[..]);
        let mel_len = mel.len();
        let n_mel_bins = 80;
        let mel = Tensor::from_vec(
            mel,
            (1, n_mel_bins, mel_len / n_mel_bins),
            &device,
        )?;

        let mut tokens = vec![
            tokenizer.token_to_id("<|startoftranscript|>").unwrap_or(50258),
            tokenizer.token_to_id("<|pl|>").unwrap_or(tokenizer.token_to_id("<|en|>").unwrap_or(50259)),
            tokenizer.token_to_id("<|transcribe|>").unwrap_or(50359),
            tokenizer.token_to_id("<|notimestamps|>").unwrap_or(50363),
        ];
        
        let eot_token = tokenizer.token_to_id("<|endoftext|>").unwrap_or(50257);
        let max_target_positions = config.max_target_positions as usize;
        let audio_features = model.encoder.forward(&mel, true)?;

        tracing::info!("Starting decoding loop...");
        for i in 0..(max_target_positions / 2) {
            let tokens_t = Tensor::new(tokens.as_slice(), &device)?.unsqueeze(0)?;
            let ys = model.decoder.forward(&tokens_t, &audio_features, i == 0)?;
            
            let (_, seq_len, _) = ys.dims3()?;
            let logits = model.decoder.final_linear(&ys.i((..1, seq_len - 1..))?)?.i(0)?.i(0)?;
            
            let prs = softmax(&logits, candle_core::D::Minus1)?;
            let logits_v: Vec<f32> = prs.to_vec1()?;
            let next_token = logits_v
                .iter()
                .enumerate()
                .max_by(|(_, u), (_, v)| u.total_cmp(v))
                .map(|(i, _)| i as u32)
                .unwrap();
                
            tokens.push(next_token);
            if next_token == eot_token || tokens.len() > max_target_positions {
                break;
            }
        }
        
        let text = tokenizer.decode(&tokens, true).map_err(|e| anyhow::anyhow!(e))?;
        tracing::info!("Transcription completed: {}", text.trim());
        Ok(text.trim().to_string())
    }).await?
}
