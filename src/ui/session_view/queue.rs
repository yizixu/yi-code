use super::*;

impl SessionView {
    pub(super) fn queue(&self, surfaces: &Surfaces, cx: &Context<Self>) -> Div {
        let snapshot = &self.snapshot;
        let header = row()
            .justify_between()
            .child(tf!("Queued · {}", "待发 · {}", snapshot.queue.len()))
            .when(self.show_writes() && !snapshot.running(), |d| {
                d.child(
                    self.action(
                        "resume",
                        t("Resume queue", "恢复队列"),
                        |id| Session::Resume { id },
                        cx,
                    )
                    .ghost(),
                )
            });
        col()
            .flex_shrink_0()
            .px_4()
            .py_2()
            .gap_1()
            .border_t_1()
            .border_color(surfaces.line)
            .child(header)
            .children(snapshot.queue.iter().map(|item| {
                let message = item.id;
                let count = item.attachment_count;
                let show_writes = self.show_writes();
                row()
                    .gap_2()
                    .flex_shrink_0()
                    .items_start()
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .text_color(surfaces.soft)
                            .when(item.notification, |d| {
                                d.child(
                                    div().text_xs().child(t("Collaboration result", "协作结果")),
                                )
                            })
                            .when(count > 0, |d| {
                                d.child(
                                    div()
                                        .text_xs()
                                        .child(tf!("Attachments × {count}", "附件 × {count}")),
                                )
                            })
                            .child(item.text.clone()),
                    )
                    .when(show_writes, |d| {
                        d.child(
                            self.action(
                                message,
                                t("Remove", "移除"),
                                move |id| Session::Dequeue { id, message },
                                cx,
                            )
                            .ghost(),
                        )
                    })
            }))
    }
}
