use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use winfsp::filesystem::{
    FileSystemContext, FileSecurity, OpenFileInfo, DirBuffer, DirMarker, DirInfo, FileInfo, VolumeInfo, WideNameInfo
};
use winfsp::{U16CStr, Result};
use winfsp::host::{FileSystemHost, VolumeParams};
use windows::Win32::Foundation::{
    STATUS_OBJECT_NAME_NOT_FOUND, STATUS_NOT_A_DIRECTORY, STATUS_FILE_IS_A_DIRECTORY
};
use winfsp_sys::{FILE_ACCESS_RIGHTS, FILE_FLAGS_AND_ATTRIBUTES};

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;

pub static RUNNING: AtomicBool = AtomicBool::new(true);

fn write_debug_log(msg: &str) {
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("c:\\Users\\empios\\Documents\\cada\\debug.txt")
    {
        use std::io::Write;
        let _ = writeln!(file, "[DEBUG] {}", msg);
    }
}

fn set_entry_name<const N: usize>(entry: &mut DirInfo<N>, name: &str) -> Result<()> {
    let name_w: Vec<u16> = name.encode_utf16().collect();
    entry.set_name_raw(name_w.as_slice())
}

#[derive(Debug, Clone)]
enum VirtualPathType {
    Root,
    Level1(String), // Either a Tag directory or a Root File
    Level2 { dir: String, filename: String }, // File inside a Tag directory
}

fn parse_virtual_path(path: &str) -> VirtualPathType {
    let normalized = path.replace('/', "\\");
    let parts: Vec<&str> = normalized.split('\\').filter(|s| !s.is_empty()).collect();
    
    match parts.len() {
        0 => VirtualPathType::Root,
        1 => VirtualPathType::Level1(parts[0].to_string()),
        _ => VirtualPathType::Level2 {
            dir: parts[0].to_string(),
            filename: parts[1..].join("\\"),
        }
    }
}

#[derive(Debug)]
pub struct FileContext {
    pub path: String,
    pub is_dir: bool,
    pub dir_buffer: DirBuffer,
    pub file: Option<std::fs::File>,
    pub delete_on_close: AtomicBool,
    pub dirty: AtomicBool,
}

pub struct CadaFs {
    db: Arc<crate::db::Database>,
    storage_dir: std::path::PathBuf,
    tx: tokio::sync::mpsc::Sender<String>,
}

impl CadaFs {
    fn is_tag(&self, name: &str) -> bool {
        if let Ok(tags) = self.db.get_all_unique_tags() {
            tags.iter().any(|t| t.eq_ignore_ascii_case(name))
        } else {
            false
        }
    }
}

impl FileSystemContext for CadaFs {
    type FileContext = FileContext;

    fn get_security_by_name(
        &self,
        file_name: &U16CStr,
        _security_descriptor: Option<&mut [c_void]>,
        _reparse_point_resolver: impl FnOnce(&U16CStr) -> Option<FileSecurity>,
    ) -> Result<FileSecurity> {
        let path = file_name.to_string_lossy();
        write_debug_log(&format!("get_security_by_name: {}", path));
        
        let vpath = parse_virtual_path(&path);
        match vpath {
            VirtualPathType::Root => {
                Ok(FileSecurity {
                    reparse: false,
                    sz_security_descriptor: 0,
                    attributes: FILE_ATTRIBUTE_DIRECTORY,
                })
            }
            VirtualPathType::Level1(name) => {
                if self.is_tag(&name) {
                    Ok(FileSecurity {
                        reparse: false,
                        sz_security_descriptor: 0,
                        attributes: FILE_ATTRIBUTE_DIRECTORY,
                    })
                } else {
                    match self.db.get_by_virtual_name_or_path(&name) {
                        Ok(Some(record)) => {
                            let attributes = if record.is_dir {
                                FILE_ATTRIBUTE_DIRECTORY
                            } else {
                                FILE_ATTRIBUTE_NORMAL
                            };
                            Ok(FileSecurity {
                                reparse: false,
                                sz_security_descriptor: 0,
                                attributes,
                            })
                        }
                        _ => Err(STATUS_OBJECT_NAME_NOT_FOUND.into()),
                    }
                }
            }
            VirtualPathType::Level2 { dir, filename } => {
                match self.db.get_file_by_tag_and_name(&dir, &filename) {
                    Ok(Some(_)) => {
                        Ok(FileSecurity {
                            reparse: false,
                            sz_security_descriptor: 0,
                            attributes: FILE_ATTRIBUTE_NORMAL,
                        })
                    }
                    _ => Err(STATUS_OBJECT_NAME_NOT_FOUND.into()),
                }
            }
        }
    }

    fn open(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        _granted_access: FILE_ACCESS_RIGHTS,
        file_info: &mut OpenFileInfo,
    ) -> Result<Self::FileContext> {
        let path = file_name.to_string_lossy();
        write_debug_log(&format!("open: {}, options={:X}", path, create_options));

        let vpath = parse_virtual_path(&path);
        match vpath {
            VirtualPathType::Root => {
                let info = file_info.as_mut();
                info.file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                info.file_size = 0;
                info.allocation_size = 0;
                info.index_number = 1;
                
                Ok(FileContext {
                    path,
                    is_dir: true,
                    dir_buffer: DirBuffer::new(),
                    file: None,
                    delete_on_close: AtomicBool::new(false),
                    dirty: AtomicBool::new(false),
                })
            }
            VirtualPathType::Level1(name) => {
                if self.is_tag(&name) {
                    let info = file_info.as_mut();
                    info.file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                    info.file_size = 0;
                    info.allocation_size = 0;
                    info.index_number = 0;
                    
                    return Ok(FileContext {
                        path,
                        is_dir: true,
                        dir_buffer: DirBuffer::new(),
                        file: None,
                        delete_on_close: AtomicBool::new(false),
                        dirty: AtomicBool::new(false),
                    });
                }
                
                match self.db.get_by_virtual_name_or_path(&name) {
                    Ok(Some(record)) => {
                        let info = file_info.as_mut();
                        info.file_attributes = if record.is_dir {
                            FILE_ATTRIBUTE_DIRECTORY
                        } else {
                            FILE_ATTRIBUTE_NORMAL
                        };
                        info.file_size = record.size;
                        info.allocation_size = record.size;
                        info.index_number = 0;

                        let file_handle = if !record.is_dir {
                            let physical_path = self.storage_dir.join(record.path.trim_start_matches('\\'));
                            let file = std::fs::OpenOptions::new()
                                .read(true)
                                .write(true)
                                .open(physical_path)
                                .map_err(|e| {
                                    write_debug_log(&format!("failed to open physical file: {:?}", e));
                                    winfsp::FspError::from(windows::Win32::Foundation::STATUS_OBJECT_NAME_NOT_FOUND)
                                })?;
                            Some(file)
                        } else {
                            None
                        };

                        Ok(FileContext {
                            path: record.path.clone(),
                            is_dir: record.is_dir,
                            dir_buffer: DirBuffer::new(),
                            file: file_handle,
                            delete_on_close: AtomicBool::new(false),
                            dirty: AtomicBool::new(false),
                        })
                    }
                    _ => Err(STATUS_OBJECT_NAME_NOT_FOUND.into()),
                }
            }
            VirtualPathType::Level2 { dir, filename } => {
                match self.db.get_file_by_tag_and_name(&dir, &filename) {
                    Ok(Some(record)) => {
                        let info = file_info.as_mut();
                        info.file_attributes = FILE_ATTRIBUTE_NORMAL;
                        info.file_size = record.size;
                        info.allocation_size = record.size;
                        info.index_number = 0;

                        let physical_path = self.storage_dir.join(record.path.trim_start_matches('\\'));
                        let file = std::fs::OpenOptions::new()
                            .read(true)
                            .open(physical_path)
                            .map_err(|e| {
                                write_debug_log(&format!("failed to open physical file in tag dir: {:?}", e));
                                winfsp::FspError::from(windows::Win32::Foundation::STATUS_OBJECT_NAME_NOT_FOUND)
                            })?;

                        Ok(FileContext {
                            path,
                            is_dir: false,
                            dir_buffer: DirBuffer::new(),
                            file: Some(file),
                            delete_on_close: AtomicBool::new(false),
                            dirty: AtomicBool::new(false),
                        })
                    }
                    _ => Err(STATUS_OBJECT_NAME_NOT_FOUND.into()),
                }
            }
        }
    }

    fn close(&self, context: Self::FileContext) {
        write_debug_log(&format!("close: {}", context.path));
    }

    fn create(
        &self,
        file_name: &U16CStr,
        create_options: u32,
        _granted_access: FILE_ACCESS_RIGHTS,
        file_attributes: FILE_FLAGS_AND_ATTRIBUTES,
        _security_descriptor: Option<&[c_void]>,
        _allocation_size: u64,
        _extra_buffer: Option<&[u8]>,
        _extra_buffer_is_reparse_point: bool,
        file_info: &mut OpenFileInfo,
    ) -> Result<Self::FileContext> {
        let path = file_name.to_string_lossy();
        write_debug_log(&format!("create: {}, options={:X}, attrs={:X}", path, create_options, file_attributes));

        let vpath = parse_virtual_path(&path);
        match vpath {
            VirtualPathType::Level2 { .. } => {
                // Deny creating files inside a tag directory. Users must place them in the root.
                return Err(windows::Win32::Foundation::STATUS_ACCESS_DENIED.into());
            }
            VirtualPathType::Level1(ref name) => {
                if self.is_tag(name) {
                    return Err(windows::Win32::Foundation::STATUS_ACCESS_DENIED.into());
                }
            }
            _ => {}
        }

        let is_dir = (create_options & 0x00000001) != 0 || (file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
        let physical_path = self.storage_dir.join(path.trim_start_matches('\\'));

        if is_dir {
            std::fs::create_dir_all(&physical_path).map_err(|e| {
                write_debug_log(&format!("failed to create physical dir: {:?}", e));
                winfsp::FspError::from(windows::Win32::Foundation::STATUS_ACCESS_DENIED)
            })?;
        } else {
            if let Some(parent) = physical_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _file = std::fs::File::create(&physical_path).map_err(|e| {
                write_debug_log(&format!("failed to create physical file: {:?}", e));
                winfsp::FspError::from(windows::Win32::Foundation::STATUS_ACCESS_DENIED)
            })?;
        }

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        let record = crate::db::FileRecord {
            id: 0,
            path: path.clone(),
            size: 0,
            modified_at: now,
            is_dir,
            content_text: None,
            tags: None,
            virtual_name: None,
        };

        if let Err(e) = self.db.insert_or_update(&record) {
            write_debug_log(&format!("DB insert error on create: {:?}", e));
            return Err(windows::Win32::Foundation::STATUS_ACCESS_DENIED.into());
        }

        let info = file_info.as_mut();
        info.file_attributes = if is_dir {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_NORMAL
        };
        info.file_size = 0;
        info.allocation_size = 0;
        info.index_number = 0;

        let file_handle = if !is_dir {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(physical_path)
                .map_err(|e| {
                    write_debug_log(&format!("failed to open created file: {:?}", e));
                    winfsp::FspError::from(windows::Win32::Foundation::STATUS_ACCESS_DENIED)
                })?;
            Some(file)
        } else {
            None
        };

        Ok(FileContext {
            path,
            is_dir,
            dir_buffer: DirBuffer::new(),
            file: file_handle,
            delete_on_close: AtomicBool::new(false),
            dirty: AtomicBool::new(true),
        })
    }

    fn cleanup(&self, context: &Self::FileContext, _file_name: Option<&U16CStr>, _flags: u32) {
        write_debug_log(&format!("cleanup: {}", context.path));
        
        let vpath = parse_virtual_path(&context.path);
        if let VirtualPathType::Level2 { .. } = vpath {
            return;
        }
        if let VirtualPathType::Level1(name) = vpath {
            if self.is_tag(&name) {
                return;
            }
        }

        let delete_on_close = context.delete_on_close.load(Ordering::SeqCst);
        if delete_on_close {
            write_debug_log(&format!("deleting file: {}", context.path));
            let _ = self.db.delete(&context.path);
            let physical_path = self.storage_dir.join(context.path.trim_start_matches('\\'));
            if context.is_dir {
                let _ = std::fs::remove_dir_all(physical_path);
            } else {
                let _ = std::fs::remove_file(physical_path);
            }
            return;
        }

        if !context.is_dir && context.dirty.swap(false, Ordering::SeqCst) {
            let physical_path = self.storage_dir.join(context.path.trim_start_matches('\\'));
            if let Ok(metadata) = std::fs::metadata(&physical_path) {
                let size = metadata.len();
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();

                if let Ok(Some(mut record)) = self.db.get(&context.path) {
                    record.size = size;
                    record.modified_at = now;
                    
                    if let Err(e) = self.db.insert_or_update(&record) {
                        write_debug_log(&format!("DB update error in cleanup: {:?}", e));
                    } else {
                        write_debug_log(&format!("Queued for indexing: {}", context.path));
                        let _ = self.tx.blocking_send(context.path.clone());
                    }
                }
            }
        }
    }

    fn get_file_info(&self, context: &Self::FileContext, file_info: &mut FileInfo) -> Result<()> {
        write_debug_log(&format!("get_file_info: {}", context.path));
        
        let vpath = parse_virtual_path(&context.path);
        match vpath {
            VirtualPathType::Root => {
                file_info.file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                file_info.file_size = 0;
                file_info.allocation_size = 0;
                file_info.index_number = 0;
                Ok(())
            }
            VirtualPathType::Level1(name) => {
                if self.is_tag(&name) {
                    file_info.file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                    file_info.file_size = 0;
                    file_info.allocation_size = 0;
                    file_info.index_number = 0;
                    Ok(())
                } else {
                    match self.db.get_by_virtual_name_or_path(&name) {
                        Ok(Some(record)) => {
                            file_info.file_attributes = if record.is_dir {
                                FILE_ATTRIBUTE_DIRECTORY
                            } else {
                                FILE_ATTRIBUTE_NORMAL
                            };
                            file_info.file_size = record.size;
                            file_info.allocation_size = record.size;
                            file_info.index_number = 0;
                            Ok(())
                        }
                        _ => Err(STATUS_OBJECT_NAME_NOT_FOUND.into()),
                    }
                }
            }
            VirtualPathType::Level2 { dir, filename } => {
                match self.db.get_file_by_tag_and_name(&dir, &filename) {
                    Ok(Some(record)) => {
                        file_info.file_attributes = FILE_ATTRIBUTE_NORMAL;
                        file_info.file_size = record.size;
                        file_info.allocation_size = record.size;
                        file_info.index_number = 0;
                        Ok(())
                    }
                    _ => Err(STATUS_OBJECT_NAME_NOT_FOUND.into()),
                }
            }
        }
    }

    fn read(&self, context: &Self::FileContext, buffer: &mut [u8], offset: u64) -> Result<u32> {
        write_debug_log(&format!("read: {}, offset={}", context.path, offset));
        if context.is_dir {
            return Err(STATUS_FILE_IS_A_DIRECTORY.into());
        }

        if let Some(ref file) = context.file {
            use std::os::windows::fs::FileExt;
            match file.seek_read(buffer, offset) {
                Ok(bytes) => Ok(bytes as u32),
                Err(_) => Ok(0), // EOF returns 0 bytes
            }
        } else {
            Err(windows::Win32::Foundation::STATUS_INVALID_HANDLE.into())
        }
    }

    fn write(
        &self,
        context: &Self::FileContext,
        buffer: &[u8],
        offset: u64,
        _write_to_eof: bool,
        _constrained_io: bool,
        file_info: &mut FileInfo,
    ) -> Result<u32> {
        write_debug_log(&format!("write: {}, offset={}, len={}", context.path, offset, buffer.len()));
        
        let vpath = parse_virtual_path(&context.path);
        if let VirtualPathType::Level2 { .. } = vpath {
            return Err(windows::Win32::Foundation::STATUS_ACCESS_DENIED.into());
        }

        if context.is_dir {
            return Err(STATUS_FILE_IS_A_DIRECTORY.into());
        }

        if let Some(ref file) = context.file {
            use std::os::windows::fs::FileExt;
            match file.seek_write(buffer, offset) {
                Ok(bytes) => {
                    context.dirty.store(true, Ordering::SeqCst);
                    let new_size = file.metadata().map(|m| m.len()).unwrap_or(offset + bytes as u64);
                    
                    file_info.file_attributes = FILE_ATTRIBUTE_NORMAL;
                    file_info.file_size = new_size;
                    file_info.allocation_size = new_size;
                    Ok(bytes as u32)
                }
                Err(e) => {
                    write_debug_log(&format!("seek_write error: {:?}", e));
                    Err(windows::Win32::Foundation::STATUS_DISK_FULL.into())
                }
            }
        } else {
            Err(windows::Win32::Foundation::STATUS_INVALID_HANDLE.into())
        }
    }

    fn read_directory(
        &self,
        context: &Self::FileContext,
        _pattern: Option<&U16CStr>,
        marker: DirMarker,
        buffer: &mut [u8],
    ) -> Result<u32> {
        let marker_str = marker.inner_as_cstr().map(|s| s.to_string_lossy()).unwrap_or_default();
        write_debug_log(&format!("read_directory: {}, marker={}", context.path, marker_str));

        if !context.is_dir {
            return Err(STATUS_NOT_A_DIRECTORY.into());
        }

        if marker.is_none() {
            let lock = context.dir_buffer.acquire(true, None)?;

            let mut dot = DirInfo::<255>::new();
            set_entry_name(&mut dot, ".")?;
            dot.file_info_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
            dot.file_info_mut().index_number = 0;
            lock.write(&mut dot)?;

            let mut dotdot = DirInfo::<255>::new();
            set_entry_name(&mut dotdot, "..")?;
            dotdot.file_info_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
            dotdot.file_info_mut().index_number = 0;
            lock.write(&mut dotdot)?;

            let vpath = parse_virtual_path(&context.path);
            match vpath {
                VirtualPathType::Root => {
                    // List tags as directories
                    if let Ok(tags) = self.db.get_all_unique_tags() {
                        for tag in tags {
                            let mut entry = DirInfo::<255>::new();
                            set_entry_name(&mut entry, &tag)?;
                            entry.file_info_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                            entry.file_info_mut().file_size = 0;
                            entry.file_info_mut().allocation_size = 0;
                            entry.file_info_mut().index_number = 0;
                            lock.write(&mut entry)?;
                        }
                    }

                    // List files that have NO tags
                    if let Ok(records) = self.db.list_directory("\\") {
                        for record in records {
                            if let Some(tags) = &record.tags {
                                if !tags.trim().is_empty() {
                                    continue; // Skip tagged files, they are in folders
                                }
                            }
                            
                            let mut entry = DirInfo::<255>::new();
                            let file_name = if let Some(ref vn) = record.virtual_name {
                                vn.as_str()
                            } else {
                                record.path.split('\\').last().unwrap_or(&record.path)
                            };
                            if file_name.is_empty() {
                                continue;
                            }
                            
                            set_entry_name(&mut entry, file_name)?;
                            entry.file_info_mut().file_attributes = if record.is_dir {
                                FILE_ATTRIBUTE_DIRECTORY
                            } else {
                                FILE_ATTRIBUTE_NORMAL
                            };
                            entry.file_info_mut().file_size = record.size;
                            entry.file_info_mut().allocation_size = record.size;
                            entry.file_info_mut().index_number = 0;
                            lock.write(&mut entry)?;
                        }
                    }
                }
                VirtualPathType::Level1(name) => {
                    if self.is_tag(&name) {
                        if let Ok(records) = self.db.get_files_by_tag(&name) {
                            for record in records {
                                let mut entry = DirInfo::<255>::new();
                                let file_name = if let Some(ref vn) = record.virtual_name {
                                    vn.as_str()
                                } else {
                                    record.path.split('\\').last().unwrap_or(&record.path)
                                };
                                if file_name.is_empty() {
                                    continue;
                                }
                                set_entry_name(&mut entry, file_name)?;
                                entry.file_info_mut().file_attributes = FILE_ATTRIBUTE_NORMAL;
                                entry.file_info_mut().file_size = record.size;
                                entry.file_info_mut().allocation_size = record.size;
                                entry.file_info_mut().index_number = 0;
                                lock.write(&mut entry)?;
                            }
                        }
                    } else {
                        // Directory that is not a tag but an untagged root folder
                        if let Ok(records) = self.db.list_directory(&context.path) {
                            for record in records {
                                let mut entry = DirInfo::<255>::new();
                                let file_name = if let Some(ref vn) = record.virtual_name {
                                    vn.as_str()
                                } else {
                                    record.path.split('\\').last().unwrap_or(&record.path)
                                };
                                if file_name.is_empty() {
                                    continue;
                                }
                                
                                set_entry_name(&mut entry, file_name)?;
                                entry.file_info_mut().file_attributes = if record.is_dir {
                                    FILE_ATTRIBUTE_DIRECTORY
                                } else {
                                    FILE_ATTRIBUTE_NORMAL
                                };
                                entry.file_info_mut().file_size = record.size;
                                entry.file_info_mut().allocation_size = record.size;
                                entry.file_info_mut().index_number = 0;
                                lock.write(&mut entry)?;
                            }
                        }
                    }
                }
                VirtualPathType::Level2 { .. } => {}
            }
        }

        let lock = context.dir_buffer.acquire(false, None)?;
        drop(lock);
        Ok(context.dir_buffer.read(marker, buffer))
    }

    fn set_basic_info(
        &self,
        context: &Self::FileContext,
        _file_attributes: u32,
        _creation_time: u64,
        _last_access_time: u64,
        _last_write_time: u64,
        _change_time: u64,
        file_info: &mut FileInfo,
    ) -> Result<()> {
        write_debug_log(&format!("set_basic_info: {}", context.path));
        
        let vpath = parse_virtual_path(&context.path);
        if let VirtualPathType::Level2 { .. } = vpath {
            return Err(windows::Win32::Foundation::STATUS_ACCESS_DENIED.into());
        }

        self.get_file_info(context, file_info)
    }

    fn set_delete(
        &self,
        context: &Self::FileContext,
        _file_name: &U16CStr,
        delete_file: bool,
    ) -> Result<()> {
        write_debug_log(&format!("set_delete: {}, delete={}", context.path, delete_file));
        
        let vpath = parse_virtual_path(&context.path);
        if let VirtualPathType::Level2 { .. } = vpath {
            return Err(windows::Win32::Foundation::STATUS_ACCESS_DENIED.into());
        }
        if let VirtualPathType::Level1(name) = vpath {
            if self.is_tag(&name) {
                return Err(windows::Win32::Foundation::STATUS_ACCESS_DENIED.into());
            }
        }

        context.delete_on_close.store(delete_file, Ordering::SeqCst);
        Ok(())
    }

    fn get_volume_info(&self, out_volume_info: &mut VolumeInfo) -> Result<()> {
        out_volume_info.total_size = 1024 * 1024 * 1024 * 100;
        out_volume_info.free_size = 1024 * 1024 * 1024 * 90;
        out_volume_info.set_volume_label("CADA");
        Ok(())
    }

    fn set_file_size(
        &self,
        context: &Self::FileContext,
        new_size: u64,
        set_allocation_size: bool,
        file_info: &mut FileInfo,
    ) -> Result<()> {
        write_debug_log(&format!("set_file_size: {}, new_size={}", context.path, new_size));
        
        let vpath = parse_virtual_path(&context.path);
        if let VirtualPathType::Level2 { .. } = vpath {
            return Err(windows::Win32::Foundation::STATUS_ACCESS_DENIED.into());
        }

        if let Some(ref file) = context.file {
            file.set_len(new_size).map_err(|e| {
                write_debug_log(&format!("set_len error: {:?}", e));
                winfsp::FspError::from(windows::Win32::Foundation::STATUS_DISK_FULL)
            })?;
            
            context.dirty.store(true, Ordering::SeqCst);
            
            file_info.file_size = new_size;
            if set_allocation_size {
                file_info.allocation_size = new_size;
            }
            Ok(())
        } else {
            Err(windows::Win32::Foundation::STATUS_INVALID_HANDLE.into())
        }
    }

    fn rename(
        &self,
        context: &Self::FileContext,
        file_name: &U16CStr,
        new_file_name: &U16CStr,
        replace_if_exists: bool,
    ) -> Result<()> {
        let path = file_name.to_string_lossy();
        let new_path = new_file_name.to_string_lossy();
        write_debug_log(&format!("rename: {} -> {}", path, new_path));
        
        let vpath = parse_virtual_path(&path);
        if let VirtualPathType::Level2 { .. } = vpath {
            return Err(windows::Win32::Foundation::STATUS_ACCESS_DENIED.into());
        }

        let old_physical = self.storage_dir.join(path.trim_start_matches('\\'));
        let new_physical = self.storage_dir.join(new_path.trim_start_matches('\\'));

        if new_physical.exists() && !replace_if_exists {
            return Err(windows::Win32::Foundation::STATUS_OBJECT_NAME_COLLISION.into());
        }

        std::fs::rename(&old_physical, &new_physical).map_err(|e| {
            write_debug_log(&format!("rename failed: {:?}", e));
            winfsp::FspError::from(windows::Win32::Foundation::STATUS_ACCESS_DENIED)
        })?;

        if let Ok(Some(mut record)) = self.db.get(&path) {
            record.path = new_path;
            let _ = self.db.insert_or_update(&record);
            let _ = self.db.delete(&path);
        }
        
        Ok(())
    }

    fn get_dir_info_by_name(
        &self,
        context: &Self::FileContext,
        file_name: &U16CStr,
        out_dir_info: &mut DirInfo<255>,
    ) -> Result<()> {
        let search_name = file_name.to_string_lossy();
        
        let vpath = parse_virtual_path(&context.path);
        match vpath {
            VirtualPathType::Root => {
                if self.is_tag(&search_name) {
                    set_entry_name(out_dir_info, &search_name)?;
                    out_dir_info.file_info_mut().file_attributes = FILE_ATTRIBUTE_DIRECTORY;
                    return Ok(());
                }

                if let Ok(Some(record)) = self.db.get_by_virtual_name_or_path(&search_name) {
                    let name = if let Some(ref vn) = record.virtual_name {
                        vn.as_str()
                    } else {
                        record.path.split('\\').last().unwrap_or(&record.path)
                    };
                    set_entry_name(out_dir_info, name)?;
                    out_dir_info.file_info_mut().file_attributes = if record.is_dir {
                        FILE_ATTRIBUTE_DIRECTORY
                    } else {
                        FILE_ATTRIBUTE_NORMAL
                    };
                    out_dir_info.file_info_mut().file_size = record.size;
                    out_dir_info.file_info_mut().allocation_size = record.size;
                    return Ok(());
                }
            }
            VirtualPathType::Level1(name) => {
                if self.is_tag(&name) {
                    if let Ok(Some(record)) = self.db.get_file_by_tag_and_name(&name, &search_name) {
                        let fname = if let Some(ref vn) = record.virtual_name {
                            vn.as_str()
                        } else {
                            record.path.split('\\').last().unwrap_or(&record.path)
                        };
                        set_entry_name(out_dir_info, fname)?;
                        out_dir_info.file_info_mut().file_attributes = FILE_ATTRIBUTE_NORMAL;
                        out_dir_info.file_info_mut().file_size = record.size;
                        out_dir_info.file_info_mut().allocation_size = record.size;
                        return Ok(());
                    }
                }
            }
            _ => {}
        }
        
        Err(STATUS_OBJECT_NAME_NOT_FOUND.into())
    }
}

pub fn mount_vfs(mount_point: &str, db: Arc<crate::db::Database>, storage_dir: std::path::PathBuf, tx: tokio::sync::mpsc::Sender<String>) -> crate::error::Result<()> {
    let mp = mount_point.to_string();
    std::thread::spawn(move || {
        write_debug_log("Starting WinFSP mount on X:");

        let mut volume_params = VolumeParams::new();
        volume_params.sector_size(512);
        volume_params.sectors_per_allocation_unit(1);
        volume_params.volume_creation_time(0);
        volume_params.volume_serial_number(1234);
        volume_params.file_info_timeout(1000);
        volume_params.case_sensitive_search(false);
        volume_params.case_preserved_names(true);
        volume_params.unicode_on_disk(true);
        volume_params.persistent_acls(false);
        volume_params.post_cleanup_when_modified_only(false);
        volume_params.pass_query_directory_pattern(false);
        volume_params.pass_query_directory_filename(true);
        volume_params.flush_and_purge_on_cleanup(true);
        volume_params.device_control(false);
        volume_params.filesystem_name("CADA");

        let fs = CadaFs { db, storage_dir, tx };
        
        let mut host: winfsp::host::FileSystemHost<CadaFs> = match winfsp::host::FileSystemHost::new(volume_params, fs) {
            Ok(h) => h,
            Err(e) => {
                write_debug_log(&format!("Failed to create host: {:?}", e));
                return;
            }
        };

        if let Err(e) = host.mount("X:") {
            write_debug_log(&format!("Failed to mount: {:?}", e));
            return;
        }

        let _ = host.start();
        write_debug_log("WinFSP started successfully");

        while RUNNING.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }

        host.stop();
        write_debug_log("WinFSP stopped");
    });
    Ok(())
}
