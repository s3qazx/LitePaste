use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::{implement, HRESULT};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Ole::*;
use windows::Win32::System::SystemServices::{MODIFIERKEYS_FLAGS, MK_LBUTTON};
use windows::Win32::UI::Shell::SHCreateStdEnumFmtEtc;
use crate::{clipboard, storage::{ClipItem, Storage}};

pub static DRAG_OUT_ACTIVE: AtomicBool = AtomicBool::new(false);
struct OleApartment;
impl Drop for OleApartment { fn drop(&mut self) { unsafe { OleUninitialize(); } } }
thread_local! { static OLE: Result<OleApartment, String> = unsafe { OleInitialize(None) }.map(|_|OleApartment).map_err(|e|e.to_string()); }

#[implement(IDataObject)]
struct ClipDataObject { entries: Vec<(u16, Vec<u8>)> }
impl ClipDataObject {
    fn find(&self, format: *const FORMATETC) -> windows::core::Result<&[u8]> {
        let f=unsafe { format.as_ref() }.ok_or_else(||windows::core::Error::from(E_POINTER))?;
        if f.dwAspect!=DVASPECT_CONTENT.0 || f.tymed & TYMED_HGLOBAL.0 as u32==0 || f.lindex != -1 { return Err(DV_E_FORMATETC.into()); }
        self.entries.iter().find(|(id,_)|*id==f.cfFormat).map(|(_,b)|b.as_slice()).ok_or_else(||DV_E_FORMATETC.into())
    }
}
#[allow(non_snake_case)]
impl IDataObject_Impl for ClipDataObject_Impl {
    fn GetData(&self, f: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        let bytes=self.find(f)?;
        let mem=clipboard::GlobalMemGuard::new(bytes).map_err(|_|windows::core::Error::from(E_OUTOFMEMORY))?;
        Ok(STGMEDIUM { tymed:TYMED_HGLOBAL.0 as u32,u:STGMEDIUM_0 { hGlobal:mem.into_raw() },pUnkForRelease:ManuallyDrop::new(None) })
    }
    fn GetDataHere(&self, _: *const FORMATETC, _: *mut STGMEDIUM) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn QueryGetData(&self, f: *const FORMATETC) -> HRESULT { self.find(f).map(|_|S_OK).unwrap_or_else(|e|e.code()) }
    fn GetCanonicalFormatEtc(&self, _: *const FORMATETC, out: *mut FORMATETC) -> HRESULT {
        if let Some(out)=unsafe {out.as_mut()} { out.ptd=std::ptr::null_mut(); } else { return E_POINTER; }
        DATA_S_SAMEFORMATETC
    }
    fn SetData(&self, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL) -> windows::core::Result<()> { Err(E_NOTIMPL.into()) }
    fn EnumFormatEtc(&self, direction:u32) -> windows::core::Result<IEnumFORMATETC> {
        if direction!=DATADIR_GET.0 as u32 { return Err(E_NOTIMPL.into()); }
        let formats:Vec<_>=self.entries.iter().map(|(id,_)|format_etc(*id)).collect();
        unsafe {SHCreateStdEnumFmtEtc(&formats)}
    }
    fn DAdvise(&self, _: *const FORMATETC, _:u32, _:Option<&IAdviseSink>) -> windows::core::Result<u32> { Err(OLE_E_ADVISENOTSUPPORTED.into()) }
    fn DUnadvise(&self, _:u32) -> windows::core::Result<()> { Err(OLE_E_ADVISENOTSUPPORTED.into()) }
    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> { Err(OLE_E_ADVISENOTSUPPORTED.into()) }
}
fn format_etc(id:u16) -> FORMATETC { FORMATETC { cfFormat:id,ptd:std::ptr::null_mut(),dwAspect:DVASPECT_CONTENT.0,lindex:-1,tymed:TYMED_HGLOBAL.0 as u32 } }
#[implement(IDropSource)]
struct ClipDropSource;
#[allow(non_snake_case)]
impl IDropSource_Impl for ClipDropSource_Impl {
    fn QueryContinueDrag(&self, escape:BOOL, keys:MODIFIERKEYS_FLAGS) -> HRESULT {
        if escape.as_bool() { DRAGDROP_S_CANCEL } else if (keys & MK_LBUTTON).0==0 { DRAGDROP_S_DROP } else { S_OK }
    }
    fn GiveFeedback(&self, _:DROPEFFECT) -> HRESULT { DRAGDROP_S_USEDEFAULTCURSORS }
}
struct ActiveDrag;
impl Drop for ActiveDrag { fn drop(&mut self) { DRAG_OUT_ACTIVE.store(false,Ordering::Release); } }
pub fn start_drag_item(item:&ClipItem, storage:&Storage) -> Result<bool,String> {
    OLE.with(|r|r.as_ref().map(|_|()).map_err(Clone::clone))?;
    let formats=match item.kind.as_str() {
        "files"=>{
            let paths:Vec<_>=item.content.lines().filter(|p|std::path::Path::new(p).exists()).map(str::to_owned).collect();
            if paths.is_empty() { return Err("文件已不存在".into()); }
            vec![(CF_HDROP.0 as u32,clipboard::hdrop_bytes(&paths))]
        },
        "image"=>{
            let path=Storage::resolve_image_source_path(item).ok_or("图片不存在")?;
            let mut formats=clipboard::image_formats(&path)?;
            formats.retain(|(id,_)|*id==CF_DIB.0 as u32);
            formats.push((CF_HDROP.0 as u32,clipboard::hdrop_bytes(&[path.to_string_lossy().into_owned()]))); formats
        },
        _=>{ let (html,rtf)=storage.get_rich_payload(item.id)?; clipboard::rich_text_formats(&item.content,(!html.is_empty()).then_some(html.as_slice()),(!rtf.is_empty()).then_some(rtf.as_slice())) }
    };
    let data:IDataObject=ClipDataObject { entries:formats.into_iter().map(|(f,b)|(f as u16,b)).collect() }.into();
    let source:IDropSource=ClipDropSource.into();
    DRAG_OUT_ACTIVE.store(true,Ordering::Release); let _guard=ActiveDrag;
    let mut effect=DROPEFFECT_NONE;
    let result=unsafe {DoDragDrop(&data,&source,DROPEFFECT_COPY,&mut effect)};
    result.ok().map_err(|e|e.to_string())?;
    Ok(result==DRAGDROP_S_DROP && effect!=DROPEFFECT_NONE)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn data_object_transfers_owned_memory() {
        OLE.with(|r|r.as_ref().map(|_|()).map_err(Clone::clone)).unwrap();
        let data:IDataObject=ClipDataObject {entries:vec![(CF_UNICODETEXT.0,b"a\0\0\0".to_vec())]}.into();
        let f=format_etc(CF_UNICODETEXT.0);
        unsafe {
            assert_eq!(data.QueryGetData(&f),S_OK);
            assert!(data.QueryGetData(&format_etc(999)).is_err());
            let mut medium=data.GetData(&f).unwrap();
            let p=windows::Win32::System::Memory::GlobalLock(medium.u.hGlobal);
            assert!(!p.is_null()); assert_eq!(std::slice::from_raw_parts(p as *const u8,4),b"a\0\0\0");
            let _=windows::Win32::System::Memory::GlobalUnlock(medium.u.hGlobal);
            ReleaseStgMedium(&mut medium);
            let enumerator=data.EnumFormatEtc(DATADIR_GET.0 as u32).unwrap();
            let mut formats=[FORMATETC::default()]; let mut fetched=0;
            enumerator.Next(&mut formats,Some(&mut fetched)).ok().unwrap();
            assert_eq!(fetched,1); assert_eq!(formats[0].cfFormat,f.cfFormat);
        }
    }
}
