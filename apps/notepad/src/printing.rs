use crate::app::App;
use seeddesk_app_documents::printing::Document;
pub fn document(app: &App) -> Option<Document> {
    let tab = app.active_tab()?;
    Some(Document::text(tab.record.title(), tab.document.text()))
}
#[cfg(test)]
mod tests {
    #[test]
    fn printing_reads_unsaved_edits_without_changing_the_document() {
        let (mut app, _scratch) = crate::app::App::scratch("printing-unsaved");
        let source = "Hello, 世界\n\n    Unsaved";
        app.active_tab_mut().unwrap().document.insert(source);
        let doc = super::document(&app).unwrap();
        let seeddesk_app_documents::printing::Content::Text(body) = &doc.content[0] else {
            panic!()
        };
        assert_eq!(body, source);
        assert_eq!(app.active_tab().unwrap().document.text(), source);
    }
}
