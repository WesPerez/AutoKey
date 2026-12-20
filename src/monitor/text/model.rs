//! Single-file deployment. Use the OS WinML CPU backend and in-memory ONNX
//! streams. No language installation, temporary model files or network calls.
use anyhow::{ensure, Context, Result};
use windows::{
    core::{Interface, HSTRING},
    Storage::Streams::{DataWriter, InMemoryRandomAccessStream, RandomAccessStreamReference},
    Win32::System::WinRT::{
        RoInitialize, RoUninitialize,
        ML::{ILearningModelSessionOptionsNative, ILearningModelSessionOptionsNative1},
        RO_INIT_MULTITHREADED,
    },
    AI::MachineLearning::{
        LearningModel, LearningModelBinding, LearningModelDevice, LearningModelDeviceKind,
        LearningModelSession, LearningModelSessionOptions, TensorFloat,
    },
};

pub(super) struct Apartment(std::marker::PhantomData<std::rc::Rc<()>>);
impl Apartment {
    pub fn new() -> Result<Self> {
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
        }
        Ok(Self(std::marker::PhantomData))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

pub(super) struct Model {
    session: LearningModelSession,
    input: HSTRING,
    output: HSTRING,
}
impl Drop for Model {
    fn drop(&mut self) {
        let _ = self.session.Close();
    }
}
impl Model {
    pub fn detector() -> Result<Self> {
        Self::load(include_bytes!("../../../vendor/ocr/det.onnx")).context("加载文字定位模型失败")
    }
    pub fn reader() -> Result<Self> {
        Self::load(include_bytes!("../../../vendor/ocr/rec.onnx")).context("加载文字识别模型失败")
    }
    fn load(bytes: &[u8]) -> Result<Self> {
        let stream = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::CreateDataWriter(&stream)?;
        writer.WriteBytes(bytes)?;
        ensure!(
            writer.StoreAsync()?.get()? as usize == bytes.len(),
            "文字模型读取不完整"
        );
        writer.DetachStream()?;
        stream.Seek(0)?;
        let reference = RandomAccessStreamReference::CreateFromStream(&stream)?;
        let model = LearningModel::LoadFromStream(&reference)?;
        // Avoid creating one spinning worker per physical core for each
        // model. Older systems without native options can use WinML defaults.
        let session =
            Self::cpu_session(&model).or_else(|_| LearningModelSession::CreateFromModel(&model))?;
        Ok(Self {
            session,
            input: "x".into(),
            output: "fetch_name_0".into(),
        })
    }
    fn cpu_session(model: &LearningModel) -> windows::core::Result<LearningModelSession> {
        let device = LearningModelDevice::Create(LearningModelDeviceKind::Cpu)?;
        let options = LearningModelSessionOptions::new()?;
        let threads = std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 4));
        unsafe {
            options
                .cast::<ILearningModelSessionOptionsNative>()?
                .SetIntraOpNumThreadsOverride(threads as u32)?;
            if let Ok(native) = options.cast::<ILearningModelSessionOptionsNative1>() {
                let _ = native.SetIntraOpThreadSpinning(0);
            }
        }
        LearningModelSession::CreateFromModelOnDeviceWithSessionOptions(model, &device, &options)
    }
    pub fn run(&self, size: [usize; 2], input: &[f32], output: &mut Vec<f32>) -> Result<()> {
        let [w, h] = size;
        let binding = LearningModelBinding::CreateFromSession(&self.session)?;
        let tensor =
            TensorFloat::CreateFromShapeArrayAndDataArray(&[1, 3, h as i64, w as i64], input)?;
        binding.Bind(&self.input, &tensor)?;
        let result = self.session.Evaluate(&binding, &HSTRING::new())?;
        let data = result
            .Outputs()?
            .Lookup(&self.output)?
            .cast::<TensorFloat>()?
            .GetAsVectorView()?;
        let n = data.Size()? as usize;
        ensure!(n > 0 && n <= 8_000_000, "文字模型输出尺寸异常");
        output.resize(n, 0.);
        ensure!(data.GetMany(0, output)? as usize == n, "文字模型输出不完整");
        Ok(())
    }
}
