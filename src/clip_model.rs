use std::path::Path;
use std::fs::File;
use std::io::Write;
use candle_core::{Device, Tensor, DType};
use candle_nn::VarBuilder;
use candle_transformers::models::clip::{ClipConfig, ClipModel};
use tokenizers::Tokenizer;

pub struct ClipEmbedder {
    model: ClipModel,
    tokenizer: Tokenizer,
    device: Device,
}

impl ClipEmbedder {
    pub async fn new(storage_dir: &Path) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let model_dir = storage_dir.join("models").join("clip");
        std::fs::create_dir_all(&model_dir)?;

        let config_path = model_dir.join("config.json");
        let tokenizer_path = model_dir.join("tokenizer.json");
        let weights_path = model_dir.join("model.safetensors");

        // Download files if not present
        if !config_path.exists() {
            tracing::info!("Downloading CLIP config...");
            download_file("https://huggingface.co/multimodalart/clip-vit-base-patch32/resolve/main/config.json", &config_path).await?;
        }
        if !tokenizer_path.exists() {
            tracing::info!("Downloading CLIP tokenizer...");
            download_file("https://huggingface.co/multimodalart/clip-vit-base-patch32/resolve/main/tokenizer.json", &tokenizer_path).await?;
        }
        if !weights_path.exists() {
            tracing::info!("Downloading CLIP weights (this may take a while)...");
            download_file("https://huggingface.co/multimodalart/clip-vit-base-patch32/resolve/main/model.safetensors", &weights_path).await?;
        }

        let device = Device::Cpu; // Run on CPU for compatibility

        // Load configuration
        let config = ClipConfig::vit_base_patch32();

        // Load weights
        let vb = unsafe {
            VarBuilder::from_mmaped_safetensors(&[weights_path], DType::F32, &device)?
        };

        // Load model
        let model = ClipModel::new(vb, &config)?;

        // Load tokenizer
        let tokenizer = Tokenizer::from_file(&tokenizer_path).map_err(|e| e.to_string())?;

        Ok(Self {
            model,
            tokenizer,
            device,
        })
    }

    pub fn get_text_embedding(&self, text: &str) -> Result<Vec<f32>, Box<dyn std::error::Error + Send + Sync>> {
        let encoding = self.tokenizer.encode(text, true).map_err(|e| e.to_string())?;
        let mut tokens = encoding.get_ids().to_vec();
        
        // Manual padding/truncation to 77 tokens for CLIP
        if tokens.len() > 77 {
            tokens.truncate(77);
        } else {
            while tokens.len() < 77 {
                tokens.push(49407); // pad with <|endoftext|> token ID (49407)
            }
        }
        
        let tokens_tensor = Tensor::new(tokens.as_slice(), &self.device)?.unsqueeze(0)?;

        let emb = self.model.get_text_features(&tokens_tensor)?;
        // L2 Normalize
        let norm = emb.sqr()?.sum_keepdim(candle_core::D::Minus1)?.sqrt()?;
        let emb_normalized = emb.broadcast_div(&norm)?;
        
        let vec = emb_normalized.squeeze(0)?.to_vec1::<f32>()?;
        // Zero-pad from 512 dimensions to 768 to fit Gemma vector size
        let mut padded = vec;
        padded.resize(768, 0.0);
        Ok(padded)
    }

    pub fn get_image_embedding<P: AsRef<Path>>(&self, path: P) -> Result<Vec<f32>, Box<dyn std::error::Error + Send + Sync>> {
        // Load image, auto-detect format from content, resize to 224x224
        let img = image::io::Reader::open(path)?
            .with_guessed_format()?
            .decode()?;
        let img = img.resize_to_fill(224, 224, image::imageops::FilterType::Triangle);
        let rgb = img.to_rgb8();
        let raw = rgb.into_raw();

        // Load into tensor (shape: 224, 224, 3) and permute to (3, 224, 224)
        let tensor = Tensor::from_vec(raw, (224, 224, 3), &self.device)?.permute((2, 0, 1))?;
        
        // Normalize with ImageNet mean/std
        let mean = Tensor::new(&[0.48145466f32, 0.4578275, 0.40821073], &self.device)?.reshape((3, 1, 1))?;
        let std = Tensor::new(&[0.26862954f32, 0.26130258, 0.2757771], &self.device)?.reshape((3, 1, 1))?;
        
        let normalized = (tensor.to_dtype(DType::F32)? / 255.0)?
            .broadcast_sub(&mean)?
            .broadcast_div(&std)?
            .unsqueeze(0)?; // shape: (1, 3, 224, 224)

        let emb = self.model.get_image_features(&normalized)?;
        // L2 Normalize
        let norm = emb.sqr()?.sum_keepdim(candle_core::D::Minus1)?.sqrt()?;
        let emb_normalized = emb.broadcast_div(&norm)?;

        let vec = emb_normalized.squeeze(0)?.to_vec1::<f32>()?;
        // Zero-pad from 512 dimensions to 768 to fit Gemma vector size
        let mut padded = vec;
        padded.resize(768, 0.0);
        Ok(padded)
    }
}

async fn download_file(url: &str, dest: &Path) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let client = reqwest::Client::new();
    let resp = client.get(url).send().await?;
    if !resp.status().is_success() {
        return Err(format!("Download failed with status: {}", resp.status()).into());
    }
    let bytes = resp.bytes().await?;
    let mut file = File::create(dest)?;
    file.write_all(&bytes)?;
    Ok(())
}
