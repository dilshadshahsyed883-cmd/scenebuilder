// SPDX-License-Identifier: AGPL-3.0-or-later
use super::*;
pub(super) use concat_api::native_production::adjustment_catalogue;
impl Studio{
    pub(super) fn live_color_operation(&mut self,op:&Value)->Result<Reply,ApiError>{
        if !self.production_transaction{return Err(refused("Color operation requires production batch"));}
        concat_api::native_production::NativeEditor::live_color_operation(self,op)
    }
    pub(super) fn live_text_operation(&mut self,op:&Value)->Result<Reply,ApiError>{
        if !self.production_transaction{return Err(refused("Text operation requires production batch"));}
        concat_mcp::production::validate_text_operation(op)?;
        concat_api::native_production::NativeEditor::live_text_operation(self,op)
    }
}
